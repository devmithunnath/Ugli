//! Dual-clock cut transcript perception tool (`get_cut_transcript`).
use super::{ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    captions::edit, cutlist::mapping::TimelineMap, model::SourceId, project::Document,
    time::FLICKS_PER_SECOND,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "get_cut_transcript".into(),
        description: "Read timed transcript words on both the original source clock and the current edited playback clock, with stable per-source word indices, cut/proposed-cut status, filler flags, speaker, and inter-word pause gaps. Supports filtering by `onlyFillers` or `matchWords`, plus lossless compact modes (`detail: \"sentences\" | \"words\"`, `compact: true`).".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string", "description": "Optional source UUID to filter words to one clip."},
                "clock": {"type": "string", "enum": ["edited", "source"], "description": "Clock used for startMs/endMs window filtering (default: edited)."},
                "detail": {"type": "string", "enum": ["words", "sentences"], "description": "Output granularity: `words` (default) or `sentences` (grouped sentence blocks)."},
                "compact": {"type": "boolean", "description": "Emit lossless token-efficient columnar format (default false in full profile, true in compact profile)."},
                "includeWordIds": {"type": "boolean", "description": "Include full synthetic wordId hashes in compact word tuples (default false)."},
                "includeCut": {"type": "boolean", "description": "Whether to include words removed by approved cuts (default: false for detail=sentences on edited clock, true otherwise)."},
                "onlyFillers": {"type": "boolean", "description": "When true, return only words flagged as fillers (um, uh, erm, er, ah, hmm, plus pause-isolated hesitant discourse markers)."},
                "matchWords": {"type": "array", "items": {"type": "string"}, "description": "Optional list of lowercase words to filter for (e.g. [\"um\", \"uh\", \"so\", \"like\"])."},
                "startMs": {"type": "number", "minimum": 0},
                "endMs": {"type": "number", "minimum": 0},
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500}
            },
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    source_id: Option<String>,
    clock: Option<String>,
    detail: Option<String>,
    compact: Option<bool>,
    include_word_ids: Option<bool>,
    include_cut: Option<bool>,
    only_fillers: Option<bool>,
    match_words: Option<Vec<String>>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn is_unambiguous_filler(norm: &str) -> bool {
    matches!(norm, "um" | "uh" | "erm" | "er" | "ah" | "hmm")
}

fn is_contextual_discourse_filler(norm: &str) -> bool {
    matches!(norm, "so" | "like" | "basically")
}

pub(crate) fn flicks_to_ms(flicks: i64) -> i64 {
    (flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64
}

pub(crate) struct WordRow {
    pub index: usize,
    pub source_id: SourceId,
    pub word_id: String,
    pub text: String,
    pub norm: String,
    pub is_filler: bool,
    pub speaker: Option<u8>,
    pub source_start_ms: i64,
    pub source_end_ms: i64,
    pub edited_start_ms: Option<i64>,
    pub edited_end_ms: Option<i64>,
    pub cut: bool,
    pub proposed_cut_id: Option<String>,
    pub gap_after_source_ms: Option<i64>,
    pub gap_after_edited_ms: Option<i64>,
}

pub(crate) fn collect_word_rows(
    doc: &Document,
    filter_source: Option<SourceId>,
) -> ToolResult<(
    Vec<WordRow>,
    TimelineMap,
    crate::cutlist::kept::RenderedTimelineClock,
)> {
    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;
    let rendered_clock =
        crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).map_err(
            |e| ToolError::internal(format!("Could not build rendered timeline clock: {e}")),
        )?;

    let mut per_source_index: HashMap<SourceId, usize> = HashMap::new();
    let mut rows: Vec<WordRow> = Vec::new();

    for w in &doc.words {
        let local_idx = {
            let entry = per_source_index.entry(w.source_id).or_insert(0);
            let idx = *entry;
            *entry += 1;
            idx
        };
        if filter_source.is_some_and(|sid| sid != w.source_id) {
            continue;
        }
        let excluded = doc.cuts.excluded_sources().contains(&w.source_id);
        let source_cuts = doc.cuts.for_source(w.source_id);
        let word_dur_flicks = (w.range.end().0 - w.range.start().0).max(0);
        let mut covered_flicks: i64 = 0;
        let mut non_pause_covered_flicks: i64 = 0;
        for c in source_cuts
            .iter()
            .filter(|c| c.removes_footage() && c.range.overlaps(w.range))
        {
            let lo = c.range.start().0.max(w.range.start().0);
            let hi = c.range.end().0.min(w.range.end().0);
            let ov = (hi - lo).max(0);
            covered_flicks += ov;
            if c.reason != crate::model::cut::CutReason::Pause {
                non_pause_covered_flicks += ov;
            }
        }
        // Keep words whose leading/trailing edge was grazed (<50%), and keep stretched ASR words
        // whose dead-air prefix was trimmed by a pause cut whenever >= 220ms of real speech
        // remains uncut (`LITE-34`). Intentional non-pause cuts (filler/retake/manual) still
        // cut any word covered > 50%.
        const MIN_KEPT_STRETCHED_FLICKS: i64 = (220 * FLICKS_PER_SECOND) / 1000;
        let uncut_flicks = (word_dur_flicks - covered_flicks).max(0);
        let removed_by_cut = excluded
            || if word_dur_flicks > 0 {
                non_pause_covered_flicks.saturating_mul(2) > word_dur_flicks
                    || (covered_flicks.saturating_mul(2) > word_dur_flicks
                        && uncut_flicks < MIN_KEPT_STRETCHED_FLICKS)
            } else {
                source_cuts
                    .iter()
                    .any(|c| c.removes_footage() && c.range.overlaps(w.range))
            };
        let proposed_cut_id = if removed_by_cut {
            None
        } else {
            source_cuts
                .iter()
                .find(|c| {
                    c.status == crate::model::cut::CutStatus::Proposed && c.range.overlaps(w.range)
                })
                .map(|c| c.id.as_uuid().to_string())
        };
        let source_start_ms = flicks_to_ms(w.range.start().0);
        let source_end_ms = flicks_to_ms(w.range.end().0);
        let (edited_start_ms, edited_end_ms) = if removed_by_cut {
            (None, None)
        } else {
            let es = rendered_clock
                .source_to_rendered(w.source_id, w.range.start())
                .map(|ms| ms.round() as i64)
                .or_else(|| {
                    timeline
                        .to_edited(w.source_id, w.range.start())
                        .ok()
                        .map(|t| flicks_to_ms(t.0))
                })
                .or_else(|| {
                    Some(
                        rendered_clock
                            .source_to_rendered_nearest(w.source_id, w.range.start())
                            .round() as i64,
                    )
                });
            let ee = rendered_clock
                .source_to_rendered(w.source_id, w.range.end())
                .map(|ms| ms.round() as i64)
                .or_else(|| {
                    timeline
                        .to_edited(w.source_id, w.range.end())
                        .ok()
                        .map(|t| flicks_to_ms(t.0))
                })
                .or_else(|| {
                    Some(
                        rendered_clock
                            .source_to_rendered_nearest(w.source_id, w.range.end())
                            .round() as i64,
                    )
                });
            let ee = match (es, ee) {
                (Some(s), Some(e)) => Some(e.max(s + 10)),
                (_, other) => other,
            };
            (es, ee)
        };
        let is_filler = w.filler || is_unambiguous_filler(&w.norm);
        rows.push(WordRow {
            index: local_idx,
            source_id: w.source_id,
            word_id: w.word_id(),
            text: edit::corrected(&doc.captions, w).to_owned(),
            norm: w.norm.clone(),
            is_filler,
            speaker: w.speaker,
            source_start_ms,
            source_end_ms,
            edited_start_ms,
            edited_end_ms,
            cut: removed_by_cut,
            proposed_cut_id,
            gap_after_source_ms: None,
            gap_after_edited_ms: None,
        });
    }

    for i in 0..rows.len() {
        if let Some(next) = rows.get(i + 1)
            && next.source_id == rows[i].source_id
        {
            rows[i].gap_after_source_ms =
                Some((next.source_start_ms - rows[i].source_end_ms).max(0));
        }
    }
    // Flag ambiguous discourse markers ("so", "like", "basically") as fillers ONLY when
    // acoustically isolated by a hesitation pause — never when used as a fluent conjunction
    // like "So before your next video call..." (`LITE-34`).
    for i in 0..rows.len() {
        if !rows[i].is_filler && is_contextual_discourse_filler(&rows[i].norm) {
            let gap_after = rows[i].gap_after_source_ms;
            let gap_before = if i > 0 && rows[i - 1].source_id == rows[i].source_id {
                rows[i - 1].gap_after_source_ms
            } else {
                None
            };
            if gap_after.is_some_and(|g| g >= 300)
                || (gap_before.is_some_and(|g| g >= 250) && gap_after.is_some_and(|g| g >= 200))
            {
                rows[i].is_filler = true;
            }
        }
    }
    let kept_positions: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.cut && r.edited_start_ms.is_some() && r.edited_end_ms.is_some())
        .map(|(i, _)| i)
        .collect();
    for pair in kept_positions.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if let (Some(a_end), Some(b_start)) = (rows[a].edited_end_ms, rows[b].edited_start_ms) {
            rows[a].gap_after_edited_ms = Some((b_start - a_end).max(0));
        }
    }

    Ok((rows, timeline, rendered_clock))
}

/// Group word rows into ultra-compact lossless sentence/clause blocks shared by
/// `get_cut_transcript(detail: "sentences")` and `get_editing_brief`.
pub(crate) fn build_sentence_blocks(
    words: &[&WordRow],
    source_index_map: &HashMap<SourceId, usize>,
    multi_source: bool,
) -> Vec<Value> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut chunk: Vec<&WordRow> = Vec::new();

    let flush = |chunk: &mut Vec<&WordRow>, out: &mut Vec<Value>| {
        if chunk.is_empty() {
            return;
        }
        let first = chunk[0];
        let last = *chunk.last().unwrap();
        let text = chunk
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let fillers = chunk.iter().filter(|w| w.is_filler).count();
        let all_cut = chunk.iter().all(|w| w.cut);
        let edited_start = chunk.iter().filter_map(|w| w.edited_start_ms).min();
        let edited_end = chunk.iter().filter_map(|w| w.edited_end_ms).max();
        let gap_ms = last
            .gap_after_edited_ms
            .or(last.gap_after_source_ms)
            .unwrap_or(0);

        let mut obj = Map::new();
        if multi_source && let Some(&si) = source_index_map.get(&first.source_id) {
            obj.insert("src".into(), json!(si));
        }
        obj.insert(
            "s".into(),
            json!([first.source_start_ms, last.source_end_ms]),
        );
        if let (Some(es), Some(ee)) = (edited_start, edited_end) {
            obj.insert("e".into(), json!([es, ee]));
        }
        if gap_ms >= 120 {
            obj.insert("gapMs".into(), json!(gap_ms));
        }
        if fillers > 0 {
            obj.insert("fillers".into(), json!(fillers));
        }
        if all_cut {
            obj.insert("cut".into(), json!(true));
        }
        obj.insert("text".into(), json!(text));
        out.push(Value::Object(obj));
        chunk.clear();
    };

    for &w in words {
        let split_before = chunk.last().is_some_and(|prev| {
            prev.source_id != w.source_id
                || prev.gap_after_source_ms.unwrap_or(0) >= 600
                || chunk.len() >= 18
        });
        if split_before {
            flush(&mut chunk, &mut blocks);
        }
        chunk.push(w);
        let ends_sentence = w.text.ends_with('.') || w.text.ends_with('!') || w.text.ends_with('?');
        if ends_sentence {
            flush(&mut chunk, &mut blocks);
        }
    }
    flush(&mut chunk, &mut blocks);
    blocks
}

pub fn execute(doc: &Document, current_revision: u64, raw_args: &Value) -> ToolResult<ToolOutcome> {
    let args: Args = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_cut_transcript arguments: {e}")))?;

    let filter_source: Option<SourceId> = match args.source_id.as_deref() {
        Some(raw) => {
            let uuid = Uuid::parse_str(raw.trim())
                .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
            let id = SourceId::try_from(uuid)
                .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
            if !doc.project.sources().iter().any(|s| s.id == id) {
                return Err(ToolError::not_found(format!("Unknown sourceId `{raw}`.")));
            }
            Some(id)
        }
        None => None,
    };

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let detail = args.detail.as_deref().unwrap_or("words");
    if !matches!(detail, "words" | "sentences") {
        return Err(ToolError::invalid("detail must be `words` or `sentences`."));
    }
    let compact = args.compact.unwrap_or(false);
    let include_word_ids = args.include_word_ids.unwrap_or(false);
    let include_cut = args
        .include_cut
        .unwrap_or(!(detail == "sentences" && clock == "edited"));
    let only_fillers = args.only_fillers.unwrap_or(false);
    let match_words: Option<std::collections::HashSet<String>> = args.match_words.map(|list| {
        list.into_iter()
            .map(|w| edit::normalized(&w))
            .filter(|w| !w.is_empty())
            .collect()
    });
    let start_ms = args.start_ms.unwrap_or(0.0);
    let end_ms = args.end_ms.unwrap_or(f64::MAX);
    if !start_ms.is_finite() || start_ms < 0.0 || !end_ms.is_finite() || end_ms <= start_ms {
        return Err(ToolError::invalid("Invalid startMs/endMs range."));
    }
    let offset = args.offset.unwrap_or(0);
    let default_limit = if detail == "sentences" { 120 } else { 200 };
    let limit = args.limit.unwrap_or(default_limit).clamp(1, 500);

    let (rows, timeline, rendered_clock) = collect_word_rows(doc, filter_source)?;

    // Apply includeCut, filler/word filters, and time-window filtering.
    let filtered: Vec<&WordRow> = rows
        .iter()
        .filter(|r| include_cut || !r.cut)
        .filter(|r| !only_fillers || r.is_filler)
        .filter(|r| {
            match_words
                .as_ref()
                .is_none_or(|set| set.is_empty() || set.contains(&r.norm))
        })
        .filter(|r| {
            let (ws, we) = if clock == "source" {
                (r.source_start_ms as f64, r.source_end_ms as f64)
            } else {
                match (r.edited_start_ms, r.edited_end_ms) {
                    (Some(es), Some(ee)) => (es as f64, ee as f64),
                    _ => {
                        let mapped = rendered_clock.source_to_rendered_nearest(
                            r.source_id,
                            crate::time::Time(
                                (r.source_start_ms as f64 * FLICKS_PER_SECOND as f64 / 1000.0)
                                    .round() as i64,
                            ),
                        );
                        (mapped, mapped)
                    }
                }
            };
            we >= start_ms && ws <= end_ms
        })
        .collect();

    if detail == "sentences" {
        let sources: Vec<String> = doc
            .project
            .sources()
            .iter()
            .map(|s| s.id.as_uuid().to_string())
            .collect();
        let src_map: HashMap<SourceId, usize> = doc
            .project
            .sources()
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id, i))
            .collect();
        let all_sentences = build_sentence_blocks(&filtered, &src_map, sources.len() > 1);
        let total = all_sentences.len();
        let page: Vec<Value> = all_sentences.into_iter().skip(offset).take(limit).collect();
        let next_offset = offset.saturating_add(page.len());
        let has_more = next_offset < total;

        let mut payload = Map::new();
        payload.insert("revision".into(), json!(current_revision));
        payload.insert("detail".into(), json!("sentences"));
        payload.insert(
            "editedDurationMs".into(),
            json!(flicks_to_ms(timeline.duration().0)),
        );
        payload.insert(
            "renderedDurationMs".into(),
            json!(rendered_clock.rendered_duration_ms.round() as i64),
        );
        if sources.len() > 1 {
            payload.insert("sources".into(), json!(sources));
        } else if let Some(first) = sources.first() {
            payload.insert("sourceId".into(), json!(first));
        }
        payload.insert("totalSentences".into(), json!(total));
        if offset > 0 {
            payload.insert("offset".into(), json!(offset));
        }
        if has_more {
            payload.insert("hasMore".into(), json!(true));
            payload.insert("nextOffset".into(), json!(next_offset));
        }
        payload.insert("sentences".into(), json!(page));
        return Ok(ToolOutcome {
            payload: Value::Object(payload),
            mutated: false,
            undo_label: String::new(),
        });
    }

    if compact {
        let total = filtered.len();
        let slice: Vec<&WordRow> = filtered.into_iter().skip(offset).take(limit).collect();
        let next_offset = offset.saturating_add(slice.len());
        let has_more = next_offset < total;

        // Hoist sourceId once per contiguous source block and pack each word as a lossless tuple:
        // [index, text, srcStartMs, srcEndMs, edStartMs, edEndMs, flags?, wordId?]
        let mut blocks: Vec<Value> = Vec::new();
        let mut cur_source: Option<SourceId> = None;
        let mut cur_words: Vec<Value> = Vec::new();
        for r in slice {
            if cur_source != Some(r.source_id) {
                if let Some(prev) = cur_source.take() {
                    blocks.push(json!({
                        "sourceId": prev.as_uuid().to_string(),
                        "words": std::mem::take(&mut cur_words),
                    }));
                }
                cur_source = Some(r.source_id);
            }
            let mut flags = String::new();
            if r.is_filler {
                flags.push('F');
            }
            if r.cut {
                flags.push('C');
            }
            if r.proposed_cut_id.is_some() {
                flags.push('P');
            }
            let mut tuple = vec![
                json!(r.index),
                json!(r.text),
                json!(r.source_start_ms),
                json!(r.source_end_ms),
                json!(r.edited_start_ms),
                json!(r.edited_end_ms),
            ];
            if !flags.is_empty() || include_word_ids {
                tuple.push(json!(flags));
            }
            if include_word_ids {
                tuple.push(json!(r.word_id));
            }
            cur_words.push(Value::Array(tuple));
        }
        if let Some(prev) = cur_source {
            blocks.push(json!({
                "sourceId": prev.as_uuid().to_string(),
                "words": cur_words,
            }));
        }

        let mut payload = Map::new();
        payload.insert("revision".into(), json!(current_revision));
        payload.insert("detail".into(), json!("words"));
        payload.insert("compact".into(), json!(true));
        payload.insert(
            "cols".into(),
            json!(["i", "t", "ss", "se", "es", "ee", "f?"]),
        );
        payload.insert(
            "editedDurationMs".into(),
            json!(flicks_to_ms(timeline.duration().0)),
        );
        payload.insert(
            "renderedDurationMs".into(),
            json!(rendered_clock.rendered_duration_ms.round() as i64),
        );
        payload.insert("total".into(), json!(total));
        if offset > 0 {
            payload.insert("offset".into(), json!(offset));
        }
        if has_more {
            payload.insert("hasMore".into(), json!(true));
            payload.insert("nextOffset".into(), json!(next_offset));
        }
        payload.insert("blocks".into(), json!(blocks));

        return Ok(ToolOutcome {
            payload: Value::Object(payload),
            mutated: false,
            undo_label: String::new(),
        });
    }

    // Legacy verbose format (100% unchanged for backward compatibility).
    let total = filtered.len();
    let page: Vec<Value> = filtered
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|r| {
            let mut row = json!({
                "index": r.index,
                "wordId": r.word_id,
                "sourceId": r.source_id.as_uuid().to_string(),
                "text": r.text,
                "isFiller": r.is_filler,
                "speaker": r.speaker,
                "cut": r.cut,
                "sourceStartMs": r.source_start_ms,
                "sourceEndMs": r.source_end_ms,
                "editedStartMs": r.edited_start_ms,
                "editedEndMs": r.edited_end_ms,
                "gapAfterSourceMs": r.gap_after_source_ms,
                "gapAfterEditedMs": r.gap_after_edited_ms,
            });
            if let Some(ref pid) = r.proposed_cut_id {
                row["proposedCutId"] = json!(pid);
            }
            row
        })
        .collect();
    let next_offset = offset.saturating_add(page.len());
    let has_more = next_offset < total;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "editedDurationMs": flicks_to_ms(timeline.duration().0),
            "renderedDurationMs": rendered_clock.rendered_duration_ms.round() as i64,
            "total": total,
            "offset": offset,
            "hasMore": has_more,
            "nextOffset": has_more.then_some(next_offset),
            "words": page,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}
