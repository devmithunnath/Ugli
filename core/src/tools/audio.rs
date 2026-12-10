//! Audio perception tools (`get_audio_levels` and `get_silences`).
//!
//! Backed by Ugli's cached 100 Hz waveform peaks (`RCPK` v2) and relative loudness
//! `SilenceMap` envelopes, mapped accurately onto both original source and edited
//! playback clocks.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    audio::{
        cache::ProjectCache,
        peaks::Peaks,
        silence::{DBFS_FLOOR, SilenceMap, SilenceOptions, WINDOW_FLICKS},
    },
    cutlist::mapping::TimelineMap,
    model::{SourceId, source::Source},
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

pub const MAX_AUDIO_LEVEL_STEPS: usize = 12_000;
const CUT_ADJACENCY_MS: f64 = 50.0;

pub fn levels_spec() -> ToolSpec {
    ToolSpec {
        name: "get_audio_levels".into(),
        description: "Inspect 5–10 ms dBFS peak and RMS audio level buckets on the edited playback clock or source clock, with cut-seam adjacency flags (max 12,000 steps per call).".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string", "description": "Optional source UUID (required on clock=source when project has multiple sources)."},
                "clock": {"type": "string", "enum": ["edited", "source"], "description": "Clock for startMs/endMs and returned buckets (default: edited)."},
                "startMs": {"type": "number", "minimum": 0},
                "endMs": {"type": "number", "minimum": 0},
                "stepMs": {"type": "number", "minimum": 5, "maximum": 1000, "description": "Bucket width in milliseconds (default: 10)."}
            },
            "additionalProperties": false
        }),
    }
}

pub fn silences_spec() -> ToolSpec {
    ToolSpec {
        name: "get_silences".into(),
        description: "Detect pauses and silence ranges on the edited or source clock using Ugli's relative speech-loudness floor with pace presets (natural=800ms, fast=500ms, faster=300ms).".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string", "description": "Optional source UUID to limit analysis to one clip."},
                "clock": {"type": "string", "enum": ["edited", "source"], "description": "Clock used to report and filter silence spans (default: edited)."},
                "mode": {"type": "string", "enum": ["natural", "fast", "faster"], "description": "Minimum pause duration preset: natural (800ms), fast (500ms), faster (300ms)."},
                "minDurationMs": {"type": "number", "minimum": 50, "description": "Optional explicit minimum silence duration in ms (overrides mode)."},
                "dbBelowSpeech": {"type": "number", "minimum": 5, "maximum": 80, "description": "Optional relative threshold below active speech level in dB (default: 25)."},
                "includeCut": {"type": "boolean", "description": "Whether to include silences already removed by cuts (default: false on edited clock, true on source clock)."}
            },
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LevelsArgs {
    source_id: Option<String>,
    clock: Option<String>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    step_ms: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SilencesArgs {
    source_id: Option<String>,
    clock: Option<String>,
    mode: Option<String>,
    min_duration_ms: Option<f64>,
    db_below_speech: Option<f64>,
    include_cut: Option<bool>,
}

fn flicks_to_ms(flicks: i64) -> f64 {
    flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64
}

fn ms_to_flicks(ms: f64) -> i64 {
    (ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn linear_to_dbfs(amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        f64::from(DBFS_FLOOR)
    } else {
        (20.0 * amplitude.log10()).max(f64::from(DBFS_FLOOR))
    }
}

fn parse_source_id<'a>(doc: &'a Document, raw: &str) -> ToolResult<&'a Source> {
    let uuid = Uuid::parse_str(raw.trim())
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    let id = SourceId::try_from(uuid)
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    doc.project
        .sources()
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{raw}`.")))
}

fn resolve_peaks(doc: &Document, source: &Source, ctx: &ToolContext<'_>) -> Option<Arc<Peaks>> {
    let key = source.id.as_uuid().to_string();
    if let Some(map) = ctx.waveforms
        && let Some(peaks) = map.get(&key)
    {
        return Some(Arc::clone(peaks));
    }
    if let Some(root) = ctx.cache_root
        && let Ok(cache) = ProjectCache::new(root, doc.project.id)
        && let Ok(paths) = cache.source(source.id, &source.file_fingerprint)
        && let Ok(peaks) = Peaks::read_cached(&paths.peaks, source.duration.0)
    {
        return Some(Arc::new(peaks));
    }
    None
}

fn resolve_silence(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<Arc<SilenceMap>> {
    if let Some(map) = ctx.silences
        && let Some(s) = map.get(&source.id)
    {
        return Some(Arc::clone(s));
    }
    if let Some(root) = ctx.cache_root
        && let Ok(cache) = ProjectCache::new(root, doc.project.id)
        && let Ok(paths) = cache.source(source.id, &source.file_fingerprint)
    {
        if let Ok(s) = SilenceMap::read_cached(&paths.silence) {
            return Some(Arc::new(s.clamped_to(source.duration)));
        }
        // Fallback: synthesize loudness envelope from cached peaks.bin if silence.json wasn't written yet.
        if let Ok(peaks) = Peaks::read_cached(&paths.peaks, source.duration.0)
            && let Some(synth) = silence_map_from_peaks(&peaks, source.duration)
        {
            return Some(Arc::new(synth));
        }
    }
    // Last fallback: synthesize from in-memory peaks if available.
    if let Some(peaks) = resolve_peaks(doc, source, ctx)
        && let Some(synth) = silence_map_from_peaks(&peaks, source.duration)
    {
        return Some(Arc::new(synth));
    }
    None
}

fn silence_map_from_peaks(peaks: &Peaks, duration: Time) -> Option<SilenceMap> {
    if duration <= Time::ZERO {
        return None;
    }
    let windows = usize::try_from((duration.0 - 1) / WINDOW_FLICKS + 1).ok()?;
    let range = TimeRange::new(Time::ZERO, duration).ok()?;
    let mut loudness = Vec::with_capacity(windows);
    let chunk_max = 16_000usize;
    let mut offset = 0usize;
    while offset < windows {
        let count = (windows - offset).min(chunk_max);
        let start = Time(offset as i64 * WINDOW_FLICKS);
        let end = Time(((offset + count) as i64 * WINDOW_FLICKS).min(duration.0));
        if end <= start {
            break;
        }
        let sub = TimeRange::new(start, end).ok()?;
        let rms = peaks.query_rms(sub, count as u32).ok()?;
        for value in rms {
            loudness.push(linear_to_dbfs(f64::from(value)) as f32);
        }
        offset += count;
    }
    let (speech_level_dbfs, _threshold, ranges) = crate::audio::silence::detect_from_loudness(
        &loudness,
        duration,
        SilenceOptions::default(),
        &crate::audio::extract::Cancellation::default(),
    )
    .ok()?;
    let _ = range;
    Some(
        SilenceMap {
            duration,
            loudness_dbfs: loudness,
            vad_speech_prob: Vec::new(),
            speech_level_dbfs,
            ranges,
        }
        .clamped_to(duration),
    )
}

fn sample_bucket_dbfs(
    peaks: Option<&Peaks>,
    silence: Option<&SilenceMap>,
    source_start: Time,
    source_end: Time,
) -> (f64, f64) {
    let Ok(range) = TimeRange::new(source_start, source_end) else {
        return (f64::from(DBFS_FLOOR), f64::from(DBFS_FLOOR));
    };
    if let Some(p) = peaks {
        let peak_amp = p
            .query(range, 1)
            .ok()
            .and_then(|v| v.first().copied())
            .map(|pair| {
                let abs_max = i32::from(pair.min).abs().max(i32::from(pair.max).abs());
                f64::from(abs_max) / 32768.0
            })
            .unwrap_or(0.0);
        let rms_amp = p
            .query_rms(range, 1)
            .ok()
            .and_then(|v| v.first().copied())
            .map(f64::from)
            .unwrap_or(0.0);
        return (linear_to_dbfs(peak_amp), linear_to_dbfs(rms_amp));
    }
    if let Some(s) = silence
        && !s.loudness_dbfs.is_empty()
    {
        let first = (source_start.0 / WINDOW_FLICKS).max(0) as usize;
        let last = ((source_end.0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(1) as usize;
        let hi = last.min(s.loudness_dbfs.len());
        let lo = first.min(hi.saturating_sub(1));
        let slice = &s.loudness_dbfs[lo..hi.max(lo + 1)];
        let peak = slice.iter().copied().fold(DBFS_FLOOR, f32::max);
        let mean_energy = slice
            .iter()
            .map(|&db| {
                if db <= DBFS_FLOOR {
                    0.0
                } else {
                    10f64.powf(f64::from(db) / 10.0)
                }
            })
            .sum::<f64>()
            / slice.len().max(1) as f64;
        let rms = if mean_energy <= 0.0 {
            f64::from(DBFS_FLOOR)
        } else {
            (10.0 * mean_energy.log10()).max(f64::from(DBFS_FLOOR))
        };
        return (f64::from(peak), rms);
    }
    (f64::from(DBFS_FLOOR), f64::from(DBFS_FLOOR))
}

pub fn execute_levels(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: LevelsArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_audio_levels arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let step_ms = args.step_ms.unwrap_or(10.0);
    if !step_ms.is_finite() || !(5.0..=1000.0).contains(&step_ms) {
        return Err(ToolError::invalid("stepMs must be between 5 and 1000."));
    }

    let filter_source = match args.source_id.as_deref() {
        Some(raw) => Some(parse_source_id(doc, raw)?),
        None => None,
    };

    if doc.project.sources().is_empty() {
        return Err(ToolError::not_found("Project has no audio/video sources."));
    }

    let mut peaks_map: HashMap<SourceId, Arc<Peaks>> = HashMap::new();
    let mut silence_map: HashMap<SourceId, Arc<SilenceMap>> = HashMap::new();
    for s in doc.project.sources() {
        if let Some(p) = resolve_peaks(doc, s, ctx) {
            peaks_map.insert(s.id, p);
        }
        if let Some(sm) = resolve_silence(doc, s, ctx) {
            silence_map.insert(s.id, sm);
        }
    }

    if clock == "source" {
        let source = match filter_source {
            Some(s) => s,
            None if doc.project.sources().len() == 1 => &doc.project.sources()[0],
            None => {
                return Err(ToolError::invalid(
                    "sourceId is required when clock is `source` and project has multiple sources.",
                ));
            }
        };
        let peaks = peaks_map.get(&source.id).map(|v| v.as_ref());
        let silence = silence_map.get(&source.id).map(|v| v.as_ref());
        if peaks.is_none() && silence.is_none() {
            return Err(ToolError::not_found(format!(
                "Audio levels are not yet prepared for source `{}`.",
                source.id.as_uuid()
            )));
        }
        let max_ms = flicks_to_ms(source.duration.0);
        let start_ms = args.start_ms.unwrap_or(0.0).clamp(0.0, max_ms);
        let end_ms = args.end_ms.unwrap_or(max_ms).clamp(0.0, max_ms);
        if !start_ms.is_finite() || !end_ms.is_finite() || end_ms <= start_ms {
            return Err(ToolError::invalid("Invalid startMs/endMs range."));
        }
        let steps = ((end_ms - start_ms) / step_ms).ceil() as usize;
        if steps > MAX_AUDIO_LEVEL_STEPS {
            return Err(ToolError::invalid(format!(
                "Requested {steps} steps, exceeding max {MAX_AUDIO_LEVEL_STEPS}. Increase stepMs or narrow the time window."
            )));
        }
        let cut_edges_ms: Vec<f64> = doc
            .cuts
            .for_source(source.id)
            .iter()
            .filter(|c| c.removes_footage())
            .flat_map(|c| {
                [
                    flicks_to_ms(c.range.start().0),
                    flicks_to_ms(c.range.end().0),
                ]
            })
            .collect();

        let mut buckets = Vec::with_capacity(steps);
        let sid_str = source.id.as_uuid().to_string();
        for i in 0..steps {
            let b_start = start_ms + i as f64 * step_ms;
            let b_end = (b_start + step_ms).min(end_ms);
            let s_start = Time(ms_to_flicks(b_start).clamp(0, source.duration.0));
            let s_end = Time(ms_to_flicks(b_end).clamp(s_start.0 + 1, source.duration.0.max(1)));
            let (peak, rms) = sample_bucket_dbfs(peaks, silence, s_start, s_end);
            let cut_adj = cut_edges_ms.iter().any(|&edge| {
                edge >= b_start - CUT_ADJACENCY_MS && edge <= b_end + CUT_ADJACENCY_MS
            });
            buckets.push(json!({
                "timeMs": round2(b_start),
                "sourceTimeMs": round2(b_start),
                "sourceId": sid_str,
                "peakDbfs": round2(peak),
                "rmsDbfs": round2(rms),
                "cutAdjacent": cut_adj,
            }));
        }
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "clock": "source",
                "sourceId": sid_str,
                "stepMs": step_ms,
                "startMs": round2(start_ms),
                "endMs": round2(end_ms),
                "speechLevelDbfs": silence.map(|s| round2(f64::from(s.speech_level_dbfs))),
                "buckets": buckets,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    // Edited clock across kept ranges.
    let kept = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute kept timeline ranges: {e}")))?;
    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline map: {e}")))?;

    let max_ms = flicks_to_ms(timeline.duration().0);
    if max_ms <= 0.0 {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "clock": "edited",
                "stepMs": step_ms,
                "startMs": 0.0,
                "endMs": 0.0,
                "speechLevelDbfs": Value::Null,
                "buckets": [],
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }
    let start_ms = args.start_ms.unwrap_or(0.0).clamp(0.0, max_ms);
    let end_ms = args.end_ms.unwrap_or(max_ms).clamp(0.0, max_ms);
    if !start_ms.is_finite() || !end_ms.is_finite() || end_ms <= start_ms {
        return Err(ToolError::invalid("Invalid startMs/endMs range."));
    }
    let steps = ((end_ms - start_ms) / step_ms).ceil() as usize;
    if steps > MAX_AUDIO_LEVEL_STEPS {
        return Err(ToolError::invalid(format!(
            "Requested {steps} steps, exceeding max {MAX_AUDIO_LEVEL_STEPS}. Increase stepMs or narrow the time window."
        )));
    }

    // Precompute edited seam timestamps (boundaries between consecutive kept ranges).
    let mut seam_ms: Vec<f64> = Vec::new();
    let mut cursor_flicks: i64 = 0;
    for (idx, seg) in kept.iter().enumerate() {
        if idx > 0 {
            seam_ms.push(flicks_to_ms(cursor_flicks));
        }
        cursor_flicks += seg.range.duration().0;
    }

    let mut had_any_audio = false;
    let mut buckets = Vec::with_capacity(steps);
    for i in 0..steps {
        let b_start = start_ms + i as f64 * step_ms;
        let b_end = (b_start + step_ms).min(end_ms);
        let mid_flicks =
            Time(ms_to_flicks((b_start + b_end) * 0.5).clamp(0, timeline.duration().0));
        let Some((sid, src_mid)) = timeline
            .to_original(mid_flicks)
            .map_err(|e| ToolError::internal(format!("Timeline mapping error: {e}")))?
        else {
            continue;
        };
        if filter_source.is_some_and(|f| f.id != sid) {
            continue;
        }
        let peaks = peaks_map.get(&sid).map(|v| v.as_ref());
        let silence = silence_map.get(&sid).map(|v| v.as_ref());
        if peaks.is_some() || silence.is_some() {
            had_any_audio = true;
        }
        let half = ms_to_flicks((b_end - b_start) * 0.5).max(1);
        let source_dur = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.duration.0)
            .unwrap_or(src_mid.0 + half);
        let s_start = Time((src_mid.0 - half).clamp(0, source_dur.saturating_sub(1)));
        let s_end = Time((src_mid.0 + half).clamp(s_start.0 + 1, source_dur.max(1)));
        let (peak, rms) = sample_bucket_dbfs(peaks, silence, s_start, s_end);
        let cut_adj = seam_ms
            .iter()
            .any(|&seam| seam >= b_start - CUT_ADJACENCY_MS && seam <= b_end + CUT_ADJACENCY_MS);
        buckets.push(json!({
            "timeMs": round2(b_start),
            "sourceTimeMs": round2(flicks_to_ms(s_start.0)),
            "sourceId": sid.as_uuid().to_string(),
            "peakDbfs": round2(peak),
            "rmsDbfs": round2(rms),
            "cutAdjacent": cut_adj,
        }));
    }

    if !had_any_audio {
        return Err(ToolError::not_found(
            "Audio levels are not yet prepared for any matching source in this project.",
        ));
    }

    let speech_level = filter_source
        .and_then(|s| silence_map.get(&s.id))
        .or_else(|| silence_map.values().next())
        .map(|s| round2(f64::from(s.speech_level_dbfs)));

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": "edited",
            "stepMs": step_ms,
            "startMs": round2(start_ms),
            "endMs": round2(end_ms),
            "speechLevelDbfs": speech_level,
            "buckets": buckets,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn execute_silences(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: SilencesArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_silences arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let mode = args.mode.as_deref().unwrap_or("natural");
    let preset_ms = match mode {
        "natural" => 800.0,
        "fast" => 500.0,
        "faster" => 300.0,
        other => {
            return Err(ToolError::invalid(format!(
                "Unknown silence mode `{other}`; expected natural, fast, or faster."
            )));
        }
    };
    let min_duration_ms = args.min_duration_ms.unwrap_or(preset_ms);
    if !min_duration_ms.is_finite() || min_duration_ms < 50.0 {
        return Err(ToolError::invalid("minDurationMs must be at least 50 ms."));
    }
    let db_below = args.db_below_speech.unwrap_or(25.0);
    if !db_below.is_finite() || !(5.0..=80.0).contains(&db_below) {
        return Err(ToolError::invalid(
            "dbBelowSpeech must be between 5 and 80.",
        ));
    }
    let include_cut = args.include_cut.unwrap_or(clock == "source");

    let filter_source = match args.source_id.as_deref() {
        Some(raw) => Some(parse_source_id(doc, raw)?),
        None => None,
    };

    let sources: Vec<&Source> = doc
        .project
        .sources()
        .iter()
        .filter(|s| filter_source.is_none_or(|f| f.id == s.id))
        .collect();
    if sources.is_empty() {
        return Err(ToolError::not_found("Project has no matching sources."));
    }

    let kept = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute kept timeline ranges: {e}")))?;
    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let opts = SilenceOptions {
        db_below_speech: db_below as f32,
        minimum_duration: Time(ms_to_flicks(min_duration_ms).max(WINDOW_FLICKS)),
        ..SilenceOptions::default()
    };

    let mut prepared_any = false;
    let mut speech_level_summary: Option<f64> = None;
    let mut threshold_summary: Option<f64> = None;
    let mut items: Vec<Value> = Vec::new();

    for source in sources {
        let Some(smap) = resolve_silence(doc, source, ctx) else {
            continue;
        };
        prepared_any = true;
        let (speech_db, thresh_db, ranges) = smap
            .analyze_with_options(opts)
            .map_err(|e| ToolError::internal(format!("Silence analysis failed: {e}")))?;
        speech_level_summary.get_or_insert(round2(f64::from(speech_db)));
        threshold_summary.get_or_insert(round2(f64::from(thresh_db)));

        let cut_edges_ms: Vec<f64> = doc
            .cuts
            .for_source(source.id)
            .iter()
            .filter(|c| c.removes_footage())
            .flat_map(|c| {
                [
                    flicks_to_ms(c.range.start().0),
                    flicks_to_ms(c.range.end().0),
                ]
            })
            .collect();

        for r in ranges {
            let avg_db = average_loudness(&smap.loudness_dbfs, r);
            if clock == "source" || include_cut {
                let s_start_ms = flicks_to_ms(r.start().0);
                let s_end_ms = flicks_to_ms(r.end().0);
                let cut_adj = cut_edges_ms.iter().any(|&edge| {
                    (edge - s_start_ms).abs() <= CUT_ADJACENCY_MS
                        || (edge - s_end_ms).abs() <= CUT_ADJACENCY_MS
                });
                let edited_start = timeline
                    .to_edited(source.id, r.start())
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)));
                let edited_end = timeline
                    .to_edited(source.id, r.end())
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)));
                let fully_cut = doc.cuts.for_source(source.id).iter().any(|c| {
                    c.removes_footage() && c.range.start() <= r.start() && c.range.end() >= r.end()
                });
                if !include_cut && fully_cut {
                    continue;
                }
                items.push(json!({
                    "sourceId": source.id.as_uuid().to_string(),
                    "sourceStartMs": round2(s_start_ms),
                    "sourceEndMs": round2(s_end_ms),
                    "editedStartMs": if fully_cut { Value::Null } else { json!(edited_start) },
                    "editedEndMs": if fully_cut { Value::Null } else { json!(edited_end) },
                    "durationMs": round2(s_end_ms - s_start_ms),
                    "averageDbfs": round2(avg_db),
                    "cut": fully_cut,
                    "cutAdjacent": cut_adj,
                }));
            } else {
                // Edited clock with includeCut=false: intersect silence range with surviving kept segments.
                for seg in kept.iter().filter(|k| k.source_id == source.id) {
                    let i_start = r.start().max(seg.range.start());
                    let i_end = r.end().min(seg.range.end());
                    if i_end <= i_start {
                        continue;
                    }
                    let dur_ms = flicks_to_ms(i_end.0 - i_start.0);
                    if dur_ms + 0.5 < min_duration_ms {
                        continue;
                    }
                    let Ok(sub_range) = TimeRange::new(i_start, i_end) else {
                        continue;
                    };
                    let sub_avg = average_loudness(&smap.loudness_dbfs, sub_range);
                    let e_start = timeline
                        .to_edited(source.id, i_start)
                        .ok()
                        .map(|t| round2(flicks_to_ms(t.0)));
                    let e_end = timeline
                        .to_edited(source.id, i_end)
                        .ok()
                        .map(|t| round2(flicks_to_ms(t.0)));
                    let s_start_ms = flicks_to_ms(i_start.0);
                    let s_end_ms = flicks_to_ms(i_end.0);
                    let cut_adj = cut_edges_ms.iter().any(|&edge| {
                        (edge - s_start_ms).abs() <= CUT_ADJACENCY_MS
                            || (edge - s_end_ms).abs() <= CUT_ADJACENCY_MS
                    });
                    items.push(json!({
                        "sourceId": source.id.as_uuid().to_string(),
                        "sourceStartMs": round2(s_start_ms),
                        "sourceEndMs": round2(s_end_ms),
                        "editedStartMs": e_start,
                        "editedEndMs": e_end,
                        "durationMs": round2(dur_ms),
                        "averageDbfs": round2(sub_avg),
                        "cut": false,
                        "cutAdjacent": cut_adj,
                    }));
                }
            }
        }
    }

    if !prepared_any {
        return Err(ToolError::not_found(
            "Audio silence maps are not yet prepared for any matching source in this project.",
        ));
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "mode": mode,
            "minDurationMs": min_duration_ms,
            "dbBelowSpeech": db_below,
            "speechLevelDbfs": speech_level_summary,
            "thresholdDbfs": threshold_summary,
            "count": items.len(),
            "silences": items,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn average_loudness(loudness: &[f32], range: TimeRange) -> f64 {
    if loudness.is_empty() {
        return f64::from(DBFS_FLOOR);
    }
    let first = (range.start().0 / WINDOW_FLICKS).max(0) as usize;
    let last = ((range.end().0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(1) as usize;
    let hi = last.min(loudness.len());
    let lo = first.min(hi.saturating_sub(1));
    let slice = &loudness[lo..hi.max(lo + 1)];
    let sum: f64 = slice.iter().map(|&v| f64::from(v)).sum();
    sum / slice.len().max(1) as f64
}

pub fn get_audio_mix_spec() -> ToolSpec {
    ToolSpec {
        name: "get_audio_mix".into(),
        description:
            "Read per-track microphone and system audio gain, mute, ducking, and capture settings."
                .into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    }
}

pub fn set_audio_mix_spec() -> ToolSpec {
    ToolSpec {
        name: "set_audio_mix".into(),
        description: "Adjust microphone and system audio gain (dB), mute flags, speech ducking (dB), or system audio capture.".into(),
        read_only: false,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "micGainDb": { "type": "number" },
                "micMuted": { "type": "boolean" },
                "systemGainDb": { "type": "number" },
                "systemMuted": { "type": "boolean" },
                "systemAudioDuckingDb": { "type": "number" },
                "captureSystemAudio": { "type": "boolean" }
            },
            "additionalProperties": false
        }),
    }
}

pub fn execute_get_audio_mix(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "audioMix": doc.project.audio_mix,
            "ffmpegFilterWithSystem": doc.project.audio_mix.build_ffmpeg_mix_filter(true),
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn execute_set_audio_mix(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let mut working = doc.clone();
    if let Some(v) = args["micGainDb"].as_f64() {
        working.project.audio_mix.mic_gain_db = v;
    }
    if let Some(v) = args["micMuted"].as_bool() {
        working.project.audio_mix.mic_muted = v;
    }
    if let Some(v) = args["systemGainDb"].as_f64() {
        working.project.audio_mix.system_gain_db = v;
    }
    if let Some(v) = args["systemMuted"].as_bool() {
        working.project.audio_mix.system_muted = v;
    }
    if let Some(v) = args["systemAudioDuckingDb"].as_f64() {
        working.project.audio_mix.system_audio_ducking_db = v;
    }
    if let Some(v) = args["captureSystemAudio"].as_bool() {
        working.project.audio_mix.capture_system_audio = v;
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let mutated = working.project.audio_mix != doc.project.audio_mix;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "audioMix": doc.project.audio_mix,
            "ffmpegFilterWithSystem": doc.project.audio_mix.build_ffmpeg_mix_filter(true),
        }),
        mutated,
        undo_label: "Update audio mix".into(),
    })
}
