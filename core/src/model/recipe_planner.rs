//! Footage-aware Reel recipe planner & visual/audio evidence analyzer (T3, T5, T8).
//!
//! Reads cached multimodal indices (speech, OCR, visual shots, mouse telemetry) and,
//! when local video files are present on disk, probes lightweight RGB & PCM windows via
//! bundled/system FFmpeg to discover real evidence for:
//! - `one_line_one_moment` (Reaction pause + payoff, or self-contained spoken claim)
//! - `show_result_first` (Opening proof A -> Failure B -> Action 1 C -> Action 2 D -> Final proof E)
//! - `before_after` (Comparable states with shared visual anchor + contact cut)
//! - `month_in_moments` (Seasonal beta: 4+ moments with trustworthy date provenance)
use super::{
    SourceId,
    source::Source,
    templates::{
        CandidateEvidence, PlanStatus, PlannedAudioPolicy, PlannedSlot, RecipeCandidate,
        ResolvedTemplatePlan, TemplateCategory, TemplateLookup, TemplateSlotKind, VideoTemplate,
        canvas_mismatch_message, is_beta_enabled, is_template_allowed_for_project,
        lookup_video_template,
    },
};
use crate::{
    audio::library::builtin_audio_library,
    media::{screen_index::ScreenEventIndex, visual_index::VisualIndex},
    project::Document,
    recording::telemetry::load_source_telemetry,
    time::FLICKS_PER_SECOND,
    tools::ToolContext,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

/// Optional user overrides / pins passed into `plan_video_template` or `apply_video_template`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRequestOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrase_cues: Option<Vec<PhraseCueRequest>>,
    #[serde(default)]
    pub premise_line: Option<String>,
    #[serde(default)]
    pub hook_title: Option<String>,
    /// Optional creator-supplied single source range `(source_id, start_flicks, end_flicks)`.
    #[serde(default)]
    pub selected_range: Option<ExplicitRange>,
    /// Optional explicit per-slot overrides (used by deterministic golden tests and creator revisions).
    #[serde(default)]
    pub slot_overrides: Vec<ExplicitSlotOverride>,
    /// Optional creator-supplied capture dates keyed by source ID for `month_in_moments`.
    #[serde(default)]
    pub moment_dates: BTreeMap<String, String>,
    /// Mute generated background music bed (voice / original sound only).
    #[serde(default)]
    pub mute_music: bool,
    /// Optional explicit mode preference (e.g. `"reaction"`, `"spoken"`, `"undated_montage"`).
    #[serde(default)]
    pub mode: Option<String>,
    /// Allow beta recipes (internal beta tests or `UGLI_ENABLE_REEL_BETA=1`).
    #[serde(default)]
    pub include_beta: bool,
    /// Optional explicit sequence version ID to branch from when planning/applying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhraseCueRequest {
    pub role: String,
    pub word_id: String,
    pub sound_id: Option<String>,
    #[serde(default)]
    pub punch_in: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplicitRange {
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplicitSlotOverride {
    #[serde(default)]
    pub instance_id: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
}

/// Lightweight 0.5-second media sample extracted from local footage when available.
#[derive(Clone, Debug)]
struct MediaSliceSample {
    time_sec: f64,
    mean_rgb: [f64; 3],
    border_rgb: [f64; 3],
    center_rgb: [f64; 3],
    audio_rms: f64,
    audio_peak: f64,
}

/// Cached plan store external to the project document so `plan_video_template` never mutates revision.
static PLAN_CACHE: OnceLock<Mutex<HashMap<String, ResolvedTemplatePlan>>> = OnceLock::new();
static MEDIA_SAMPLE_CACHE: OnceLock<Mutex<HashMap<String, Vec<MediaSliceSample>>>> =
    OnceLock::new();

fn plan_cache() -> &'static Mutex<HashMap<String, ResolvedTemplatePlan>> {
    PLAN_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn media_sample_cache() -> &'static Mutex<HashMap<String, Vec<MediaSliceSample>>> {
    MEDIA_SAMPLE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn store_cached_plan(plan: ResolvedTemplatePlan) {
    if let Ok(mut guard) = plan_cache().lock() {
        if guard.len() > 128 {
            guard.clear();
        }
        guard.insert(plan.plan_id.clone(), plan);
    }
}

pub fn get_cached_plan(plan_id: &str) -> Option<ResolvedTemplatePlan> {
    plan_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(plan_id).cloned())
}

pub fn sec_to_flicks(sec: f64) -> i64 {
    (sec * FLICKS_PER_SECOND as f64).round() as i64
}

pub fn flicks_to_sec(flicks: i64) -> f64 {
    flicks as f64 / FLICKS_PER_SECOND as f64
}

pub fn project_media_fingerprints(doc: &Document) -> Vec<String> {
    doc.project
        .sources()
        .iter()
        .map(|s| {
            format!(
                "{}:{}:{}",
                s.id.as_uuid(),
                s.file_fingerprint.size_bytes,
                s.duration.0
            )
        })
        .collect()
}

pub(super) fn find_ffmpeg(ctx: &ToolContext<'_>) -> Option<PathBuf> {
    crate::media::locate::MediaTools::locate(ctx.resources.unwrap_or(Path::new("")), None)
        .ok()
        .map(|t| t.ffmpeg)
}

fn rgb_distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

/// Probe a source file at 0.5-second resolution (32x18 RGB + 8kHz mono PCM) in a single
/// fast FFmpeg invocation per stream, cached by `(path, size_bytes, duration)`.
fn probe_source_samples(source: &Source, ctx: &ToolContext<'_>) -> Vec<MediaSliceSample> {
    if !source.local_path().is_some_and(std::path::Path::is_file) {
        return Vec::new();
    }
    let cache_key = format!(
        "{}:{}:{}",
        source.path.display(),
        source.file_fingerprint.size_bytes,
        source.duration.0
    );
    if let Ok(guard) = media_sample_cache().lock()
        && let Some(cached) = guard.get(&cache_key)
    {
        return cached.clone();
    }

    let Some(ffmpeg) = find_ffmpeg(ctx) else {
        return Vec::new();
    };
    let duration_sec = flicks_to_sec(source.duration.0).clamp(0.5, 180.0);
    let step_sec = 0.5_f64;

    // 1. Decode 2 fps tiny RGB24 frames (32x18 -> 1728 bytes/frame)
    let video_out = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &source.path.to_string_lossy(),
            "-vf",
            "fps=2,scale=32:18",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();

    // 2. Decode 8 kHz mono s16le PCM for RMS + click transient peak per 0.5s window
    let audio_out = if source.has_audio {
        Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                &source.path.to_string_lossy(),
                "-vn",
                "-f",
                "s16le",
                "-ac",
                "1",
                "-ar",
                "8000",
                "-",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let frame_bytes = 32 * 18 * 3;
    let frame_count = video_out.len() / frame_bytes;
    let samples_per_bin = (8000.0 * step_sec) as usize;
    let mut result = Vec::with_capacity(frame_count.max(1));

    for idx in 0..frame_count {
        let base = idx * frame_bytes;
        let frame = &video_out[base..base + frame_bytes];
        let (mut mr, mut mg, mut mb) = (0.0, 0.0, 0.0);
        let (mut br, mut bg, mut bb, mut bn) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
        let (mut cr, mut cg, mut cb, mut cn) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);

        for y in 0..18usize {
            for x in 0..32usize {
                let o = (y * 32 + x) * 3;
                let r = frame[o] as f64;
                let g = frame[o + 1] as f64;
                let b = frame[o + 2] as f64;
                mr += r;
                mg += g;
                mb += b;
                if y < 4 || !(4..28).contains(&x) {
                    br += r;
                    bg += g;
                    bb += b;
                    bn += 1.0;
                }
                if (6..12).contains(&y) && (10..22).contains(&x) {
                    cr += r;
                    cg += g;
                    cb += b;
                    cn += 1.0;
                }
            }
        }
        let total = (32 * 18) as f64;
        let (mut sum_sq, mut peak, mut count) = (0.0_f64, 0.0_f64, 0usize);
        let a_start = idx * samples_per_bin * 2;
        let a_end = ((idx + 1) * samples_per_bin * 2).min(audio_out.len() & !1);
        if a_start < a_end {
            for chunk in audio_out[a_start..a_end].as_chunks::<2>().0 {
                let s = i16::from_le_bytes(*chunk) as f64 / 32768.0;
                sum_sq += s * s;
                peak = peak.max(s.abs());
                count += 1;
            }
        }
        let rms = if count > 0 {
            (sum_sq / count as f64).sqrt()
        } else {
            0.0
        };
        let t = (idx as f64 * step_sec).min(duration_sec);
        result.push(MediaSliceSample {
            time_sec: t,
            mean_rgb: [mr / total, mg / total, mb / total],
            border_rgb: [br / bn.max(1.0), bg / bn.max(1.0), bb / bn.max(1.0)],
            center_rgb: [cr / cn.max(1.0), cg / cn.max(1.0), cb / cn.max(1.0)],
            audio_rms: rms,
            audio_peak: peak,
        });
    }

    if let Ok(mut guard) = media_sample_cache().lock() {
        if guard.len() > 64 {
            guard.clear();
        }
        guard.insert(cache_key, result.clone());
    }
    result
}

/// Detect the exact audible transient onset inside a built-in SFX library WAV so contact
/// sound accents align to the audible transient rather than leading silence (T6).
pub fn measure_sfx_transient_offset_ms(sfx_id: &str, cache_root: &Path) -> i64 {
    let Ok(wav_path) = crate::audio::library::ensure_library_wav(sfx_id, cache_root) else {
        return 0;
    };
    let Ok(bytes) = std::fs::read(&wav_path) else {
        return 0;
    };
    if bytes.len() < 48 || !bytes.starts_with(b"RIFF") {
        return 0;
    }
    // Parse standard PCM WAV header (sample rate at offset 24, channels at 22, data chunk scan)
    let channels = u16::from_le_bytes([bytes[22], bytes[23]]).max(1) as usize;
    let sample_rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]).max(8000);
    let mut pos = 12usize;
    let mut data_slice: &[u8] = &[];
    while pos + 8 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if tag == b"data" {
            let end = (pos + len).min(bytes.len());
            data_slice = &bytes[pos..end];
            break;
        }
        pos = pos.saturating_add(len);
    }
    if data_slice.len() < 4 {
        return 0;
    }
    let frame_bytes = channels * 2;
    let mut peak = 0.0_f64;
    for frame in data_slice.chunks_exact(frame_bytes) {
        let s = (i16::from_le_bytes([frame[0], frame[1]]) as f64 / 32768.0).abs();
        if s > peak {
            peak = s;
        }
    }
    if peak < 1e-4 {
        return 0;
    }
    let threshold = peak * 0.25;
    for (idx, frame) in data_slice.chunks_exact(frame_bytes).enumerate() {
        let s = (i16::from_le_bytes([frame[0], frame[1]]) as f64 / 32768.0).abs();
        if s >= threshold {
            return ((idx as f64 / sample_rate as f64) * 1000.0).round() as i64;
        }
    }
    0
}

fn active_sources(doc: &Document) -> Vec<&Source> {
    doc.project
        .sources()
        .iter()
        .filter(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .collect()
}

fn find_source<'a>(doc: &'a Document, id_str: &str) -> Option<&'a Source> {
    doc.project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == id_str)
}

fn source_words_in_range(doc: &Document, sid: SourceId, start: i64, end: i64) -> Vec<String> {
    doc.words
        .iter()
        .filter(|w| w.source_id == sid && w.range.start().0 >= start && w.range.end().0 <= end)
        .map(|w| w.text.clone())
        .collect()
}

pub(super) fn source_screen_index(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<ScreenEventIndex> {
    let cache = crate::audio::cache::ProjectCache::new(ctx.cache_root?, doc.project.id).ok()?;
    let paths = cache.source(source.id, &source.file_fingerprint).ok()?;
    ScreenEventIndex::read_cached(&paths.screen_events).ok()
}

fn source_ocr_hits(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Vec<(i64, i64, String)> {
    let Some(idx) = source_screen_index(doc, source, ctx) else {
        return Vec::new();
    };
    idx.events
        .into_iter()
        .map(|ev| {
            let txt = ev
                .ocr_texts
                .iter()
                .map(|o| o.text.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let label = if txt.is_empty() { ev.summary } else { txt };
            (ev.start_flicks, ev.end_flicks, label)
        })
        .collect()
}

fn source_shot_boundaries(doc: &Document, source: &Source, ctx: &ToolContext<'_>) -> Vec<i64> {
    let Some(root) = ctx.cache_root else {
        return Vec::new();
    };
    let Ok(cache) = crate::audio::cache::ProjectCache::new(root, doc.project.id) else {
        return Vec::new();
    };
    let Ok(paths) = cache.source(source.id, &source.file_fingerprint) else {
        return Vec::new();
    };
    let Ok(vis) = VisualIndex::read_cached(&paths.visual_index) else {
        return Vec::new();
    };
    vis.shots.into_iter().map(|s| s.start_flicks).collect()
}

fn source_mouse_clicks(doc: &Document, source: &Source, ctx: &ToolContext<'_>) -> Vec<i64> {
    use crate::recording::telemetry::MouseEventKind;
    load_source_telemetry(doc.project.id, source, ctx.cache_root)
        .map(|t| {
            t.events
                .into_iter()
                .filter(|e| {
                    matches!(
                        e.kind,
                        MouseEventKind::LeftDown
                            | MouseEventKind::RightDown
                            | MouseEventKind::DoubleClick
                    )
                })
                .map(|e| e.time_flicks)
                .collect()
        })
        .unwrap_or_default()
}

fn make_plan_id(
    template: &VideoTemplate,
    base_revision: u64,
    fingerprints: &[String],
    options: &PlanRequestOptions,
) -> String {
    let mut h = Sha256::new();
    h.update(template.id.as_bytes());
    h.update(template.recipe_version.as_bytes());
    h.update(base_revision.to_le_bytes());
    for fp in fingerprints {
        h.update(fp.as_bytes());
    }
    if let Ok(opt_json) = serde_json::to_string(options) {
        h.update(opt_json.as_bytes());
    }
    let hex = format!("{:x}", h.finalize());
    format!("plan-{}-{}", template.id, &hex[..12])
}

fn assign_edited_offsets(slots: &mut [PlannedSlot]) {
    let mut cursor = 0_i64;
    for slot in slots.iter_mut() {
        let dur = (slot.end_flicks - slot.start_flicks).max(0);
        slot.edited_start_flicks = cursor;
        cursor += dur;
        slot.edited_end_flicks = cursor;
    }
}

/// Read-only footage-aware planner for any active Reel recipe (T3, T5, T8).
/// Never mutates `doc` or advances its revision.
pub fn plan_reel_recipe(
    doc: &Document,
    base_revision: u64,
    template_id: &str,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> Result<ResolvedTemplatePlan, PlanLookupError> {
    let allow_beta = options.include_beta || is_beta_enabled();
    let template = match lookup_video_template(template_id, allow_beta) {
        TemplateLookup::Active(t) => t,
        TemplateLookup::Retired { normalized_id } => {
            return Err(PlanLookupError::Retired(normalized_id));
        }
        TemplateLookup::Unknown => {
            return Err(PlanLookupError::Unknown(template_id.trim().to_string()));
        }
    };

    if !is_template_allowed_for_project(&template, &doc.project) {
        return Err(PlanLookupError::CanvasMismatch(canvas_mismatch_message(
            &template,
            &doc.project,
        )));
    }

    let resolved_base_id = crate::tools::versions::resolve_clean_template_base_version_id(
        doc,
        options.base_version_id.as_deref(),
    )
    .map_err(PlanLookupError::Invalid)?;
    let hydrated_base_doc = match resolved_base_id.as_deref() {
        Some(base_id) => {
            let mut base = crate::tools::versions::document_for_version(doc, base_id)
                .map_err(PlanLookupError::Invalid)?;
            if crate::tools::versions::is_live_template_generated(&base) {
                super::templates::strip_all_prior_template_layers(&mut base);
            }
            Some(base)
        }
        None if crate::tools::versions::is_live_template_generated(doc) => {
            let mut base = doc.clone();
            super::templates::strip_all_prior_template_layers(&mut base);
            Some(base)
        }
        None => None,
    };
    let planning_doc = hydrated_base_doc.as_ref().unwrap_or(doc);

    let fingerprints = project_media_fingerprints(planning_doc);
    let plan_id = make_plan_id(&template, base_revision, &fingerprints, options);

    let mut plan = match template.id.as_str() {
        id if super::reel_styles::is_clip_style(id) => super::reel_styles::plan(
            planning_doc,
            &template,
            base_revision,
            plan_id,
            fingerprints,
            options,
            ctx,
        ),
        "one_line_one_moment" => plan_one_line_one_moment(
            planning_doc,
            base_revision,
            &template,
            plan_id,
            fingerprints,
            options,
            ctx,
        ),
        "show_result_first" => plan_show_result_first(
            planning_doc,
            base_revision,
            &template,
            plan_id,
            fingerprints,
            options,
            ctx,
        ),
        "before_after" => plan_before_after(
            planning_doc,
            base_revision,
            &template,
            plan_id,
            fingerprints,
            options,
            ctx,
        ),
        "month_in_moments" => plan_month_in_moments(
            planning_doc,
            base_revision,
            &template,
            plan_id,
            fingerprints,
            options,
            ctx,
        ),
        _ if template.declarative.is_some() => plan_declarative_recipe(
            planning_doc,
            base_revision,
            &template,
            plan_id,
            fingerprints,
            options,
        ),
        _ => return Err(PlanLookupError::Unknown(template.id)),
    };
    plan.base_version_id = resolved_base_id;

    // Apply any explicit slotOverrides cleanly onto the resolved plan while preserving
    // the original slot in `alternatives` so the creator can always switch back.
    if !options.slot_overrides.is_empty() && !plan.slots.is_empty() {
        let portrait = super::reel_styles::is_clip_style(&template.id);
        let mut modified = false;
        for ov in &options.slot_overrides {
            let Some(src) = find_source(planning_doc, &ov.source_id) else {
                if portrait {
                    return Err(PlanLookupError::Invalid(
                        "Unknown source for portrait phrase override.".into(),
                    ));
                }
                continue;
            };
            if planning_doc.cuts.excluded_sources().contains(&src.id) {
                if portrait {
                    return Err(PlanLookupError::Invalid(
                        "Choose an included portrait source.".into(),
                    ));
                }
                continue;
            }
            let target = plan.slots.iter_mut().find(|s| {
                ov.instance_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty() && s.instance_id == id)
                    || s.role == ov.role
            });
            let Some(slot) = target else {
                if portrait {
                    return Err(PlanLookupError::Invalid(
                        "Unknown portrait phrase role.".into(),
                    ));
                }
                continue;
            };
            if let Some(caption) = &ov.caption {
                if !portrait || caption.chars().count() > 512 {
                    return Err(PlanLookupError::Invalid(
                        "Portrait captions support up to 512 characters per phrase.".into(),
                    ));
                }
                slot.caption = Some(caption.trim().to_owned());
            }
            let s_clamped = ov.start_flicks.clamp(0, src.duration.0.saturating_sub(1));
            let e_clamped = ov.end_flicks.clamp(s_clamped + 1, src.duration.0);
            if super::reel_styles::is_clip_style(&template.id)
                && let Some(label) = &ov.label
                && !label.trim().is_empty()
            {
                slot.label = Some(label.trim().chars().take(48).collect());
            }
            if slot.source_id != ov.source_id
                || slot.start_flicks != s_clamped
                || slot.end_flicks != e_clamped
            {
                let prev_source = slot.source_id.clone();
                let prev_start = slot.start_flicks;
                let prev_end = slot.end_flicks;
                if !slot.alternatives.iter().any(|a| {
                    a.source_id == prev_source
                        && a.start_flicks == prev_start
                        && a.end_flicks == prev_end
                }) {
                    slot.alternatives.insert(
                        0,
                        RecipeCandidate {
                            candidate_id: format!("orig-{}", slot.instance_id),
                            role: slot.role.clone(),
                            source_id: prev_source,
                            start_flicks: prev_start,
                            end_flicks: prev_end,
                            score: 0.90,
                            reason: "Original recommended shot.".into(),
                            evidence: slot.evidence.clone(),
                        },
                    );
                }
                slot.alternatives.retain(|a| {
                    !(a.source_id == ov.source_id
                        && a.start_flicks == s_clamped
                        && a.end_flicks == e_clamped)
                });
                slot.source_id = ov.source_id.clone();
                slot.start_flicks = s_clamped;
                slot.end_flicks = e_clamped;
                if !portrait && let Some(ref lbl) = ov.label {
                    slot.label = Some(lbl.clone());
                }
                if super::reel_styles::is_clip_style(&template.id)
                    && ov.label.as_deref().is_none_or(|s| s.trim().is_empty())
                {
                    slot.label = None;
                }
                slot.reason = "Creator-selected shot override.".into();
                modified = true;
            }
        }
        if modified {
            assign_edited_offsets(&mut plan.slots);
            if plan.template_id == "before_after" && plan.slots.len() >= 2 {
                let cache_dir = ctx
                    .cache_root
                    .map(Path::to_path_buf)
                    .or_else(crate::tools::default_cache_root)
                    .unwrap_or_else(|| std::env::temp_dir().join("ugli-audio-library"));
                let sfx_offset_ms = measure_sfx_transient_offset_ms("sfx_pop", &cache_dir);
                let cut_edited = plan.slots[0].edited_end_flicks;
                plan.audio_policy.accent_at_edited_flicks =
                    Some((cut_edited - (sfx_offset_ms * FLICKS_PER_SECOND / 1000)).max(0));
            }
        }
    }

    if super::reel_styles::is_clip_style(&template.id) {
        super::reel_styles::resolve_cues(planning_doc, &mut plan, options, ctx)
            .map_err(PlanLookupError::Invalid)?;
    } else if options.phrase_cues.is_some() {
        return Err(PlanLookupError::Invalid(
            "Phrase cues require a portrait style.".into(),
        ));
    }
    store_cached_plan(plan.clone());
    Ok(plan)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanLookupError {
    Invalid(String),
    Retired(String),
    Unknown(String),
    CanvasMismatch(String),
}

/// Footage-aware planner for declarative composable templates (Hooks, Bodies, Closings, Looks, Audio, and Custom Templates).
fn plan_declarative_recipe(
    doc: &Document,
    base_revision: u64,
    template: &VideoTemplate,
    plan_id: String,
    fingerprints: Vec<String>,
    options: &PlanRequestOptions,
) -> ResolvedTemplatePlan {
    let decl = template
        .declarative
        .as_ref()
        .expect("plan_declarative_recipe requires declarative spec");
    let active_sources: Vec<&Source> = doc
        .project
        .sources()
        .iter()
        .filter(|s| !doc.cuts.excluded_sources().contains(&s.id) && s.duration.0 > 0)
        .collect();

    let mut audio_policy = PlannedAudioPolicy {
        music_library_id: decl.music_library_id.clone(),
        muted: options.mute_music || decl.music_library_id.is_none(),
        music_gain_db: decl.music_gain_db,
        music_ducking_db: decl.music_ducking_db,
        accent_sfx_id: decl.sfx_cues.first().map(|c| c.library_id.clone()),
        accent_at_edited_flicks: None,
        preserve_pause_spans: vec![],
        let_original_sound_through_instance: None,
    };

    if active_sources.is_empty() {
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::NeedsInput,
            fit_score: 0.0,
            fit_reason: "Import at least one 9:16 portrait clip to preview or apply this template."
                .into(),
            mode: template.slot_kind.id().into(),
            missing_roles: vec![template.slot_kind.id().into()],
            fallback_suggestion: Some("Add a portrait clip to the project first.".into()),
            premise_line: options
                .hook_title
                .clone()
                .or_else(|| options.premise_line.clone()),
            slots: vec![],
            audio_policy,
            warnings: vec![],
        };
    }

    // Parallel treatment layers (Look / Audio) target the full project without slicing instances
    if template.slot_kind.is_parallel_layer() {
        let first = active_sources[0];
        let mut slots = vec![PlannedSlot {
            instance_id: format!("{}-layer-0", template.id),
            role: template.slot_kind.id().into(),
            label: Some(template.name.clone()),
            caption: None,
            cue: None,
            source_id: first.id.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: first.duration.0,
            edited_start_flicks: 0,
            edited_end_flicks: first.duration.0,
            reason: format!(
                "Applies `{}` non-destructively across {} source(s).",
                template.name,
                active_sources.len()
            ),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        }];
        assign_edited_offsets(&mut slots);
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Ready,
            fit_score: 0.92,
            fit_reason: format!(
                "Ready to layer `{}` ({}) over your 9:16 timeline.",
                template.name,
                template.slot_kind.label()
            ),
            mode: template.slot_kind.id().into(),
            missing_roles: vec![],
            fallback_suggestion: None,
            premise_line: options
                .hook_title
                .clone()
                .or_else(|| options.premise_line.clone()),
            slots,
            audio_policy,
            warnings: vec![],
        };
    }

    let mut slots: Vec<PlannedSlot> = Vec::new();
    let target_flicks = sec_to_flicks(decl.target_duration_ms.max(500) as f64 / 1000.0);

    if let Some(ref explicit) = options.selected_range
        && let Some(src) = find_source(doc, &explicit.source_id)
    {
        let s0 = explicit
            .start_flicks
            .clamp(0, src.duration.0.saturating_sub(1));
        let s1 = explicit.end_flicks.clamp(s0 + 1, src.duration.0);
        slots.push(PlannedSlot {
            instance_id: format!("{}-range-0", template.id),
            role: template.slot_kind.id().into(),
            label: options
                .hook_title
                .clone()
                .or_else(|| options.premise_line.clone())
                .or_else(|| decl.text_cues.first().map(|c| c.text.clone())),
            caption: None,
            cue: None,
            source_id: src.id.as_uuid().to_string(),
            start_flicks: s0,
            end_flicks: s1,
            edited_start_flicks: 0,
            edited_end_flicks: s1 - s0,
            reason: "Uses creator-selected source range.".into(),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        });
    } else if let Some(slice_ms) = decl.beat_slice_ms {
        let slice_flicks = sec_to_flicks(slice_ms.max(100) as f64 / 1000.0);
        let count = usize::from(decl.max_slices.max(4)).min(16);
        for i in 0..count {
            let src = active_sources[i % active_sources.len()];
            let stride = (src.duration.0 / (count.max(1) as i64)).max(slice_flicks);
            let s0 = ((i as i64) * stride) % src.duration.0.saturating_sub(slice_flicks).max(1);
            let s1 = (s0 + slice_flicks).min(src.duration.0).max(s0 + 1);
            let cue_label = decl.text_cues.get(i).map(|c| c.text.clone());
            slots.push(PlannedSlot {
                instance_id: format!("{}-beat-{i}", template.id),
                role: format!("{}_{}", template.slot_kind.id(), i + 1),
                label: cue_label,
                caption: None,
                cue: None,
                source_id: src.id.as_uuid().to_string(),
                start_flicks: s0,
                end_flicks: s1,
                edited_start_flicks: 0,
                edited_end_flicks: s1 - s0,
                reason: format!(
                    "Beat-synced {:.2}s slice #{}.",
                    slice_ms as f64 / 1000.0,
                    i + 1
                ),
                evidence: CandidateEvidence::default(),
                alternatives: vec![],
            });
        }
    } else if let Some(bw_ms) = decl.bw_opener_ms {
        // Two-part Hook (B&W opener -> full color reveal snap)
        let src = active_sources[0];
        let bw_f = sec_to_flicks(bw_ms.max(400) as f64 / 1000.0)
            .min(src.duration.0 / 2)
            .max(1);
        let end_f = target_flicks.min(src.duration.0).max(bw_f + 1);
        slots.push(PlannedSlot {
            instance_id: format!("{}-bw-0", template.id),
            role: "bw_opener".into(),
            label: Some(
                options
                    .hook_title
                    .clone()
                    .unwrap_or_else(|| "B&W > color".into()),
            ),
            caption: None,
            cue: None,
            source_id: src.id.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: bw_f,
            edited_start_flicks: 0,
            edited_end_flicks: bw_f,
            reason: "Desaturated opener holding for the snap beat.".into(),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        });
        slots.push(PlannedSlot {
            instance_id: format!("{}-color-1", template.id),
            role: "color_reveal".into(),
            label: decl.text_cues.get(1).map(|c| c.text.clone()),
            caption: None,
            cue: None,
            source_id: src.id.as_uuid().to_string(),
            start_flicks: bw_f,
            end_flicks: end_f,
            edited_start_flicks: bw_f,
            edited_end_flicks: end_f,
            reason: "Instant color reveal right on the snap beat.".into(),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        });
        audio_policy.accent_at_edited_flicks = Some(bw_f);
    } else {
        // Standard sequential block: select opening/closing/body span(s) across available sources
        let desired_slots = match template.slot_kind {
            TemplateSlotKind::Hook => 1usize,
            TemplateSlotKind::Closing => {
                if active_sources.len() >= 2 && template.required_roles.len() >= 2 {
                    2
                } else {
                    1
                }
            }
            _ => active_sources.len().clamp(1, 3),
        };
        let per_slot = (target_flicks / desired_slots as i64).max(FLICKS_PER_SECOND / 2);
        for i in 0..desired_slots {
            let src = active_sources[i % active_sources.len()];
            let (s0, s1) =
                if template.slot_kind == TemplateSlotKind::Closing && i == desired_slots - 1 {
                    let start = src.duration.0.saturating_sub(per_slot);
                    (start, src.duration.0)
                } else {
                    let start = ((i as i64) * per_slot / 2).min(src.duration.0.saturating_sub(1));
                    let end = (start + per_slot).min(src.duration.0).max(start + 1);
                    (start, end)
                };
            let label = if i == 0 {
                options
                    .hook_title
                    .clone()
                    .or_else(|| options.premise_line.clone())
                    .or_else(|| decl.text_cues.first().map(|c| c.text.clone()))
            } else {
                decl.text_cues.get(i).map(|c| c.text.clone())
            };
            slots.push(PlannedSlot {
                instance_id: format!("{}-slot-{i}", template.id),
                role: template
                    .required_roles
                    .get(i)
                    .map(|r| r.role.clone())
                    .unwrap_or_else(|| template.slot_kind.id().into()),
                label,
                caption: None,
                cue: None,
                source_id: src.id.as_uuid().to_string(),
                start_flicks: s0,
                end_flicks: s1,
                edited_start_flicks: 0,
                edited_end_flicks: s1 - s0,
                reason: format!(
                    "Selected {:.1}s {} clip from source {}.",
                    flicks_to_sec(s1 - s0),
                    template.slot_kind.label().to_lowercase(),
                    i + 1
                ),
                evidence: CandidateEvidence::default(),
                alternatives: vec![],
            });
        }
    }

    assign_edited_offsets(&mut slots);
    if audio_policy.accent_at_edited_flicks.is_none() && slots.len() >= 2 {
        audio_policy.accent_at_edited_flicks = Some(slots[1].edited_start_flicks);
    }

    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status: PlanStatus::Ready,
        fit_score: 0.90,
        fit_reason: format!(
            "Planned {} ({}) across {} slot(s) for 9:16 portrait.",
            template.name,
            template.slot_kind.label(),
            slots.len()
        ),
        mode: template.slot_kind.id().into(),
        missing_roles: vec![],
        fallback_suggestion: None,
        premise_line: options
            .hook_title
            .clone()
            .or_else(|| options.premise_line.clone()),
        slots,
        audio_policy,
        warnings: vec![],
    }
}

/// Validate that a cached or supplied plan is still valid for the current document state.
pub fn validate_plan_for_document(
    plan: &ResolvedTemplatePlan,
    doc: &Document,
) -> Result<(), String> {
    let hydrated_base = match plan.base_version_id.as_deref() {
        Some(base_id) => {
            let mut base = crate::tools::versions::document_for_version(doc, base_id)?;
            if crate::tools::versions::is_live_template_generated(&base) {
                super::templates::strip_all_prior_template_layers(&mut base);
            }
            Some(base)
        }
        None if crate::tools::versions::is_live_template_generated(doc) => {
            let mut base =
                match crate::tools::versions::resolve_clean_template_base_version_id(doc, None)? {
                    Some(clean_id) => crate::tools::versions::document_for_version(doc, &clean_id)?,
                    None => doc.clone(),
                };
            if crate::tools::versions::is_live_template_generated(&base) {
                super::templates::strip_all_prior_template_layers(&mut base);
            }
            Some(base)
        }
        None => None,
    };
    let doc = hydrated_base.as_ref().unwrap_or(doc);
    let sources = doc.project.sources();
    if sources.is_empty() {
        return Err("Add at least one video clip before applying a Reel recipe.".into());
    }
    let current_fps = project_media_fingerprints(doc);
    if !plan.media_fingerprints.is_empty() && plan.media_fingerprints != current_fps {
        return Err("Project media changed since this plan was generated; replan first.".into());
    }
    if plan.status == PlanStatus::NeedsInput {
        return Err(plan
            .fallback_suggestion
            .clone()
            .unwrap_or_else(|| "Required footage evidence is missing for this recipe.".into()));
    }
    if plan.slots.is_empty() {
        return Err("Resolved plan contains no playable shots.".into());
    }
    if super::reel_styles::is_clip_style(&plan.template_id) {
        let kept = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
            .map_err(|e| e.to_string())?;
        let mut duration = 0i64;
        for slot in &plan.slots {
            if let Some(cue) = &slot.cue
                && !doc.words.iter().any(|w| {
                    w.range.start().0 == cue.source_flicks
                        && w.word_id() == cue.word_id
                        && w.source_id.as_uuid().to_string() == slot.source_id
                        && cue.source_flicks >= slot.start_flicks
                        && w.range.end().0 <= slot.end_flicks
                })
            {
                return Err(format!(
                    "The spoken cue for {} changed. Replan this passage.",
                    slot.role
                ));
            }
            if !kept.iter().any(|span| {
                span.source_id.as_uuid().to_string() == slot.source_id
                    && span.range.start().0 <= slot.start_flicks
                    && span.range.end().0 >= slot.end_flicks
            }) {
                return Err(
                    "The selected phrase extends outside kept footage. Choose another passage."
                        .into(),
                );
            }
            duration = duration.saturating_add(slot.end_flicks.saturating_sub(slot.start_flicks));
        }
        if duration > sec_to_flicks(60.0) || plan.slots.len() > 48 {
            return Err(
                "A portrait style edit can contain up to 60 seconds and 48 phrases.".into(),
            );
        }
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    for slot in &plan.slots {
        if !seen_ids.insert(slot.instance_id.as_str()) {
            return Err(format!(
                "Duplicate slot instance ID `{}`.",
                slot.instance_id
            ));
        }
        let Some(src) = find_source(doc, &slot.source_id) else {
            return Err(format!(
                "Plan references unknown source `{}`.",
                slot.source_id
            ));
        };
        if doc.cuts.excluded_sources().contains(&src.id) {
            return Err(format!(
                "Plan references excluded source `{}`; include it or replan.",
                slot.source_id
            ));
        }
        if slot.start_flicks < 0
            || slot.end_flicks <= slot.start_flicks
            || slot.end_flicks > src.duration.0
        {
            return Err(format!(
                "Slot `{}` range [{}, {}) is outside source bounds [0, {}).",
                slot.role, slot.start_flicks, slot.end_flicks, src.duration.0
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Recipe 1: One line, one moment (`one_line_one_moment`)
// ---------------------------------------------------------------------------
fn plan_one_line_one_moment(
    doc: &Document,
    base_revision: u64,
    template: &VideoTemplate,
    plan_id: String,
    fingerprints: Vec<String>,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> ResolvedTemplatePlan {
    let sources = active_sources(doc);
    let custom_line = options
        .premise_line
        .as_deref()
        .or(options.hook_title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if sources.is_empty() {
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::NeedsInput,
            fit_score: 0.0,
            fit_reason: "No included video clips are available in this project.".into(),
            mode: "needs_input".into(),
            missing_roles: vec!["moment".into()],
            fallback_suggestion: Some(
                "Import a video with a reaction beat or self-contained spoken claim.".into(),
            ),
            premise_line: custom_line,
            slots: vec![],
            audio_policy: PlannedAudioPolicy::silent_voice_first(),
            warnings: vec!["No included sources.".into()],
        };
    }

    // 1. Creator-supplied explicit range works offline even when no model/analysis is available!
    if let Some(ref manual) = options.selected_range
        && let Some(src) = find_source(doc, &manual.source_id)
        && !doc.cuts.excluded_sources().contains(&src.id)
    {
        let s = manual
            .start_flicks
            .clamp(0, src.duration.0.saturating_sub(1));
        let e = manual.end_flicks.clamp(s + 1, src.duration.0);
        let dur_sec = flicks_to_sec(e - s);
        let mode = options.mode.clone().unwrap_or_else(|| {
            if dur_sec > 13.0 {
                "spoken".into()
            } else {
                "reaction".into()
            }
        });
        let words = source_words_in_range(doc, src.id, s, e);
        let premise = custom_line
            .unwrap_or_else(|| derive_premise_from_words(&words, "Wait for this moment."));
        let mut slots = vec![PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-moment".into(),
            role: "moment".into(),
            label: Some(premise.clone()),
            source_id: src.id.as_uuid().to_string(),
            start_flicks: s,
            end_flicks: e,
            edited_start_flicks: 0,
            edited_end_flicks: e - s,
            reason: "Creator-selected range preserved intact.".into(),
            evidence: CandidateEvidence {
                word_ids: vec![],
                ocr_hits: vec![],
                audio_rms: 0.0,
                visual_delta: 0.0,
                anchor_similarity: None,
                click_at_flicks: None,
                date_provenance: None,
            },
            alternatives: vec![],
        }];
        assign_edited_offsets(&mut slots);
        let audio_policy = if mode == "reaction" && !options.mute_music {
            PlannedAudioPolicy {
                music_library_id: Some("ambient_pulse".into()),
                muted: false,
                music_gain_db: -21.0,
                music_ducking_db: -10.0,
                accent_sfx_id: None,
                accent_at_edited_flicks: None,
                preserve_pause_spans: vec![(0, e - s)],
                let_original_sound_through_instance: None,
            }
        } else {
            PlannedAudioPolicy {
                preserve_pause_spans: if mode == "reaction" {
                    vec![(0, e - s)]
                } else {
                    vec![]
                },
                ..PlannedAudioPolicy::silent_voice_first()
            }
        };
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Ready,
            fit_score: 0.92,
            fit_reason: "Using creator-selected range and premise line with pause preserved."
                .into(),
            mode,
            missing_roles: vec![],
            fallback_suggestion: None,
            premise_line: Some(premise),
            slots,
            audio_policy,
            warnings: vec![],
        };
    }

    // 2. Automatic detection: look for a reaction moment (pause -> payoff + 1s hold) OR a spoken claim.
    type ReactionCandidate<'a> = (f64, &'a Source, i64, i64, (i64, i64), f64, f64);
    let mut reaction_candidates: Vec<ReactionCandidate<'_>> = Vec::new();
    let mut spoken_candidates: Vec<(f64, &Source, i64, i64, Vec<String>)> = Vec::new();

    for src in &sources {
        let samples = probe_source_samples(src, ctx);
        let dur_sec = flicks_to_sec(src.duration.0);

        // 2a. Reaction mode detector: find quiet pause (>= 0.8s) followed by visual delta or reaction beat
        if samples.len() >= 6 {
            let mut best_jump_idx: Option<usize> = None;
            let mut best_jump_delta = 0.0_f64;
            for i in 2..samples.len() {
                let d = rgb_distance(samples[i - 1].center_rgb, samples[i].center_rgb);
                if d > best_jump_delta {
                    best_jump_delta = d;
                    best_jump_idx = Some(i);
                }
            }
            if let Some(j) = best_jump_idx
                && best_jump_delta >= 22.0
            {
                let payoff_sec = samples[j].time_sec;
                // Check for a real low-energy pause just before payoff_sec
                let pre_slice: Vec<&MediaSliceSample> = samples
                    .iter()
                    .filter(|s| {
                        s.time_sec >= (payoff_sec - 2.5).max(0.0) && s.time_sec < payoff_sec
                    })
                    .collect();
                let quiet_bins = pre_slice.iter().filter(|s| s.audio_rms < 0.04).count();
                let has_pause = quiet_bins >= 2;
                let start_sec = (payoff_sec - 4.0).max(0.0);
                // Hold the reaction for at least ~1.0–2.5s after payoff
                let end_sec = (payoff_sec + 3.0).min(dur_sec);
                let span_sec = end_sec - start_sec;
                if (4.0..=12.5).contains(&span_sec) {
                    let score = (0.55
                        + (best_jump_delta / 180.0).min(0.25)
                        + if has_pause { 0.18 } else { 0.0 })
                    .min(0.98);
                    let pause_start = sec_to_flicks((payoff_sec - 2.0).max(start_sec) - start_sec);
                    let pause_end = sec_to_flicks(payoff_sec - start_sec);
                    reaction_candidates.push((
                        score,
                        src,
                        sec_to_flicks(start_sec),
                        sec_to_flicks(end_sec),
                        (pause_start.max(0), pause_end.max(0)),
                        best_jump_delta,
                        samples[j].audio_rms,
                    ));
                }
            }
        }

        // 2b. Spoken claim detector: self-contained spoken passage (6..35s)
        let src_words: Vec<_> = doc
            .words
            .iter()
            .filter(|w| w.source_id == src.id && !w.filler)
            .collect();
        if src_words.len() >= 6 {
            let w_start = src_words.first().unwrap().range.start().0;
            let w_end = src_words.last().unwrap().range.end().0;
            let span_sec = flicks_to_sec(w_end - w_start);
            if span_sec >= 4.0 {
                let target_end = if span_sec > 35.0 {
                    w_start + sec_to_flicks(30.0)
                } else {
                    (w_end + sec_to_flicks(0.4)).min(src.duration.0)
                };
                let start = (w_start - sec_to_flicks(0.2)).max(0);
                let text_words: Vec<String> = src_words.iter().map(|w| w.text.clone()).collect();
                let score = if (12.0..=35.0).contains(&span_sec) {
                    0.86
                } else {
                    0.76
                };
                spoken_candidates.push((score, src, start, target_end, text_words));
            }
        }
    }

    // Deterministic tie-breaking: highest score, then lowest source order, then earliest start
    reaction_candidates.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.order.cmp(&b.1.order))
            .then_with(|| a.2.cmp(&b.2))
    });
    spoken_candidates.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.order.cmp(&b.1.order))
            .then_with(|| a.2.cmp(&b.2))
    });

    let prefer_spoken = options.mode.as_deref() == Some("spoken");
    let prefer_reaction = options.mode.as_deref() == Some("reaction");

    if !prefer_spoken
        && let Some(&(score, src, start, end, pause_span, delta, rms)) = reaction_candidates.first()
        && (prefer_reaction || score >= spoken_candidates.first().map_or(0.0, |s| s.0) - 0.05)
    {
        let words = source_words_in_range(doc, src.id, start, end);
        let premise = custom_line
            .unwrap_or_else(|| derive_premise_from_words(&words, "Wait for the moment it clicks."));
        let alts: Vec<RecipeCandidate> = reaction_candidates
            .iter()
            .skip(1)
            .take(2)
            .enumerate()
            .map(|(idx, c)| RecipeCandidate {
                candidate_id: format!("alt-moment-{}", idx + 1),
                role: "moment".into(),
                source_id: c.1.id.as_uuid().to_string(),
                start_flicks: c.2,
                end_flicks: c.3,
                score: c.0,
                reason: "Alternate candid reaction window.".into(),
                evidence: CandidateEvidence {
                    visual_delta: c.5,
                    audio_rms: c.6,
                    ..Default::default()
                },
            })
            .collect();
        let mut slots = vec![PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-moment".into(),
            role: "moment".into(),
            label: Some(premise.clone()),
            source_id: src.id.as_uuid().to_string(),
            start_flicks: start,
            end_flicks: end,
            edited_start_flicks: 0,
            edited_end_flicks: end - start,
            reason:
                "Detected candid setup, intentional pause (preserved), and visible reaction hold."
                    .into(),
            evidence: CandidateEvidence {
                visual_delta: delta,
                audio_rms: rms,
                ..Default::default()
            },
            alternatives: alts,
        }];
        assign_edited_offsets(&mut slots);
        let audio_policy = if options.mute_music {
            PlannedAudioPolicy {
                preserve_pause_spans: vec![pause_span],
                ..PlannedAudioPolicy::silent_voice_first()
            }
        } else {
            PlannedAudioPolicy {
                music_library_id: Some("ambient_pulse".into()),
                muted: false,
                music_gain_db: -21.0,
                music_ducking_db: -10.0,
                accent_sfx_id: None,
                accent_at_edited_flicks: None,
                preserve_pause_spans: vec![pause_span],
                let_original_sound_through_instance: None,
            }
        };
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Ready,
            fit_score: score,
            fit_reason: "Found a real reaction beat with an intentional pause; automatic pause removal is disabled in the reaction span.".into(),
            mode: "reaction".into(),
            missing_roles: vec![],
            fallback_suggestion: None,
            premise_line: Some(premise),
            slots,
            audio_policy,
            warnings: vec![],
        };
    }

    if let Some((score, src, start, end, words)) = spoken_candidates.first() {
        let premise = custom_line
            .unwrap_or_else(|| derive_premise_from_words(words, "One clear point worth keeping."));
        let mut slots = vec![PlannedSlot {
            caption: None,            cue: None,
            instance_id: "inst-moment".into(),
            role: "moment".into(),
            label: Some(premise.clone()),
            source_id: src.id.as_uuid().to_string(),
            start_flicks: *start,
            end_flicks: *end,
            edited_start_flicks: 0,
            edited_end_flicks: *end - *start,
            reason: "Self-contained spoken claim kept intact with pinned premise separate from phrase captions.".into(),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        }];
        assign_edited_offsets(&mut slots);
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Ready,
            fit_score: *score,
            fit_reason: "Selected one self-contained spoken claim with original voice first."
                .into(),
            mode: "spoken".into(),
            missing_roles: vec![],
            fallback_suggestion: None,
            premise_line: Some(premise),
            slots,
            audio_policy: PlannedAudioPolicy::silent_voice_first(),
            warnings: vec![],
        };
    }

    // Weak evidence -> truthful NeedsInput fallback (never fabricates a fake payoff!)
    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status: PlanStatus::NeedsInput,
        fit_score: 0.20,
        fit_reason: "No clear candid reaction beat or self-contained spoken claim was found in the current footage.".into(),
        mode: "needs_input".into(),
        missing_roles: vec!["payoff_or_spoken_claim".into()],
        fallback_suggestion: Some(
            "Select a manual range and premise line, add a spoken clip, or switch to Show the result first / Before → after.".into(),
        ),
        premise_line: custom_line,
        slots: vec![],
        audio_policy: PlannedAudioPolicy::silent_voice_first(),
        warnings: vec!["Weak visual and transcript evidence for One line, one moment.".into()],
    }
}

// ---------------------------------------------------------------------------
// Recipe 2: Show the result first (`show_result_first`)
// ---------------------------------------------------------------------------
fn plan_show_result_first(
    doc: &Document,
    base_revision: u64,
    template: &VideoTemplate,
    plan_id: String,
    fingerprints: Vec<String>,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> ResolvedTemplatePlan {
    let sources = active_sources(doc);
    if sources.is_empty() {
        return needs_input_plan(
            plan_id,
            template,
            base_revision,
            fingerprints,
            vec![
                "opening_proof",
                "starting_state",
                "action_1",
                "action_2",
                "final_proof",
            ],
            "Import a screen recording or build demo showing a real outcome.",
        );
    }

    // 1. Explicit pinned slot overrides (used for the 16-second golden compiler test & creator revisions!)
    if options.slot_overrides.len() >= 2 {
        let mut slots = Vec::new();
        for (idx, ov) in options.slot_overrides.iter().enumerate() {
            let Some(src) = find_source(doc, &ov.source_id) else {
                return needs_input_plan(
                    plan_id,
                    template,
                    base_revision,
                    fingerprints,
                    vec![&ov.role],
                    &format!(
                        "Unknown source `{}` in slot override `{}`.",
                        ov.source_id, ov.role
                    ),
                );
            };
            let inst_id = ov
                .instance_id
                .clone()
                .unwrap_or_else(|| format!("inst-{}-{}", ov.role, idx));
            let s = ov.start_flicks.clamp(0, src.duration.0.saturating_sub(1));
            let e = ov.end_flicks.clamp(s + 1, src.duration.0);
            let default_label = if ov.role == "opening_proof" {
                options
                    .hook_title
                    .clone()
                    .or_else(|| options.premise_line.clone())
                    .or_else(|| Some("Working result".into()))
            } else {
                None
            };
            // Build a deterministic runner-up opener candidate so creator can replace the opener
            let alts = if ov.role == "opening_proof" && e + sec_to_flicks(1.0) <= src.duration.0 {
                vec![RecipeCandidate {
                    candidate_id: "alt-opener-1".into(),
                    role: "opening_proof".into(),
                    source_id: ov.source_id.clone(),
                    start_flicks: (s + sec_to_flicks(0.5)).min(src.duration.0 - (e - s)),
                    end_flicks: (e + sec_to_flicks(0.5)).min(src.duration.0),
                    score: 0.88,
                    reason: "Alternate opening proof window (+0.5s).".into(),
                    evidence: CandidateEvidence::default(),
                }]
            } else {
                vec![]
            };
            slots.push(PlannedSlot {
                caption: None,
                cue: None,
                instance_id: inst_id,
                role: ov.role.clone(),
                label: ov.label.clone().or(default_label),
                source_id: ov.source_id.clone(),
                start_flicks: s,
                end_flicks: e,
                edited_start_flicks: 0,
                edited_end_flicks: 0,
                reason: format!("Pinned slot `{}`.", ov.role),
                evidence: CandidateEvidence::default(),
                alternatives: alts,
            });
        }
        assign_edited_offsets(&mut slots);
        let audio_policy = if options.mute_music {
            PlannedAudioPolicy::silent_voice_first()
        } else {
            PlannedAudioPolicy {
                music_library_id: Some("ambient_pulse".into()),
                muted: false,
                music_gain_db: -20.0,
                music_ducking_db: -12.0,
                accent_sfx_id: None,
                accent_at_edited_flicks: None,
                preserve_pause_spans: vec![],
                let_original_sound_through_instance: None,
            }
        };
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Ready,
            fit_score: 0.96,
            fit_reason: "Compiled pinned Show the result first sequence (A -> B -> C -> D -> E)."
                .into(),
            mode: "result_first".into(),
            missing_roles: vec![],
            fallback_suggestion: None,
            premise_line: options
                .hook_title
                .clone()
                .or_else(|| options.premise_line.clone()),
            slots,
            audio_policy,
            warnings: vec![],
        };
    }

    // 2. Blind footage-aware planning across unannotated raw footage!
    // Pick the strongest primary source (longest or richest visual transitions)
    let primary = sources
        .iter()
        .copied()
        .max_by(|a, b| {
            a.duration
                .cmp(&b.duration)
                .then_with(|| b.order.cmp(&a.order))
        })
        .unwrap();
    let sid_str = primary.id.as_uuid().to_string();
    let dur_sec = flicks_to_sec(primary.duration.0);
    let samples = probe_source_samples(primary, ctx);
    let ocr_hits = source_ocr_hits(doc, primary, ctx);
    let _shots = source_shot_boundaries(doc, primary, ctx);
    let clicks = source_mouse_clicks(doc, primary, ctx);

    // Segment the source into visually coherent plateaus (clusters where consecutive RGB delta < 24)
    #[derive(Clone, Debug)]
    struct VisualPlateau {
        start_sec: f64,
        end_sec: f64,
        mean_rgb: [f64; 3],
        max_audio_peak: f64,
        mean_audio_rms: f64,
        has_click: bool,
    }

    let mut plateaus: Vec<VisualPlateau> = Vec::new();
    if !samples.is_empty() {
        let mut cur_start = samples[0].time_sec;
        let mut cur_rgb = samples[0].mean_rgb;
        let mut sum_rgb = samples[0].mean_rgb;
        let mut cnt = 1.0;
        let mut max_peak = samples[0].audio_peak;
        let mut sum_rms = samples[0].audio_rms;

        for idx in 1..samples.len() {
            let d = rgb_distance(cur_rgb, samples[idx].mean_rgb);
            // A short white flash (1 bin) inside a plateau is a click highlight, not a new plateau
            let is_brief_flash = d > 35.0
                && idx + 1 < samples.len()
                && rgb_distance(cur_rgb, samples[idx + 1].mean_rgb) < 22.0;
            if d > 24.0 && !is_brief_flash {
                let end_sec = samples[idx].time_sec;
                if end_sec - cur_start >= 1.2 {
                    let has_click = max_peak > 0.25
                        || clicks.iter().any(|&c| {
                            let cs = flicks_to_sec(c);
                            cs >= cur_start && cs <= end_sec
                        });
                    plateaus.push(VisualPlateau {
                        start_sec: cur_start,
                        end_sec,
                        mean_rgb: [sum_rgb[0] / cnt, sum_rgb[1] / cnt, sum_rgb[2] / cnt],
                        max_audio_peak: max_peak,
                        mean_audio_rms: sum_rms / cnt,
                        has_click,
                    });
                }
                cur_start = samples[idx].time_sec;
                cur_rgb = samples[idx].mean_rgb;
                sum_rgb = samples[idx].mean_rgb;
                cnt = 1.0;
                max_peak = samples[idx].audio_peak;
                sum_rms = samples[idx].audio_rms;
            } else {
                if !is_brief_flash {
                    sum_rgb[0] += samples[idx].mean_rgb[0];
                    sum_rgb[1] += samples[idx].mean_rgb[1];
                    sum_rgb[2] += samples[idx].mean_rgb[2];
                    cnt += 1.0;
                    cur_rgb = [sum_rgb[0] / cnt, sum_rgb[1] / cnt, sum_rgb[2] / cnt];
                }
                max_peak = max_peak.max(samples[idx].audio_peak);
                sum_rms += samples[idx].audio_rms;
            }
        }
        if dur_sec - cur_start >= 1.2 {
            let has_click = max_peak > 0.25
                || clicks.iter().any(|&c| {
                    let cs = flicks_to_sec(c);
                    cs >= cur_start && cs <= dur_sec
                });
            plateaus.push(VisualPlateau {
                start_sec: cur_start,
                end_sec: dur_sec,
                mean_rgb: [sum_rgb[0] / cnt, sum_rgb[1] / cnt, sum_rgb[2] / cnt],
                max_audio_peak: max_peak,
                mean_audio_rms: sum_rms / cnt,
                has_click,
            });
        }
    }

    // Identify distinct visual states:
    // - Outcome (result): latest settled plateau in the second half that is visually distinct from the earliest plateau
    let start_plateau = plateaus.first().cloned();
    let result_plateau = plateaus
        .iter()
        .rev()
        .find(|p| {
            p.end_sec - p.start_sec >= 1.5
                && p.start_sec >= dur_sec * 0.45
                && start_plateau
                    .as_ref()
                    .is_some_and(|st| rgb_distance(st.mean_rgb, p.mean_rgb) >= 32.0)
        })
        .cloned();

    // If no verifiable outcome exists -> truthful chronological walkthrough fallback!
    let Some(res_p) = result_plateau else {
        let fallback_end = sec_to_flicks(dur_sec.min(12.0)).max(1);
        let mut slots = vec![PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-walkthrough".into(),
            role: "chronological_walkthrough".into(),
            label: Some("Walkthrough".into()),
            source_id: sid_str,
            start_flicks: 0,
            end_flicks: fallback_end,
            edited_start_flicks: 0,
            edited_end_flicks: fallback_end,
            reason:
                "No distinct verified outcome state detected; offering a chronological walkthrough."
                    .into(),
            evidence: CandidateEvidence::default(),
            alternatives: vec![],
        }];
        assign_edited_offsets(&mut slots);
        return ResolvedTemplatePlan {
            plan_id,
            template_id: template.id.clone(),
            template_name: template.name.clone(),
            recipe_version: template.recipe_version.clone(),
            base_revision,
            base_version_id: None,
            media_fingerprints: fingerprints,
            status: PlanStatus::Fallback,
            fit_score: 0.35,
            fit_reason: "No verifiable outcome state found beyond the opening state; switched to an explicit chronological walkthrough fallback.".into(),
            mode: "chronological_fallback".into(),
            missing_roles: vec!["opening_proof".into(), "final_proof".into()],
            fallback_suggestion: Some(
                "Record the final working outcome or switch to a chronological walkthrough.".into(),
            ),
            premise_line: None,
            slots,
            audio_policy: PlannedAudioPolicy::silent_voice_first(),
            warnings: vec!["No verifiable working result found for Show the result first.".into()],
        };
    };

    let st_p = start_plateau.unwrap();

    // Find intermediate distinct action plateaus between `st_p` and `res_p`
    // Prefer plateaus that are visually distinct from BOTH start & result (and from each other!) and/or have clicks/activity.
    let mut actions: Vec<VisualPlateau> = plateaus
        .iter()
        .filter(|p| {
            p.start_sec >= st_p.end_sec - 0.1
                && p.end_sec <= res_p.start_sec + 0.1
                && p.end_sec - p.start_sec >= 1.5
                && rgb_distance(p.mean_rgb, st_p.mean_rgb) >= 24.0
                && rgb_distance(p.mean_rgb, res_p.mean_rgb) >= 24.0
        })
        .cloned()
        .collect();

    // Prioritize plateaus with audible clicks / interaction bursts, keeping chronological order
    actions.sort_by(|a, b| {
        b.has_click
            .cmp(&a.has_click)
            .then_with(|| b.max_audio_peak.total_cmp(&a.max_audio_peak))
            .then_with(|| a.start_sec.total_cmp(&b.start_sec))
    });
    // Keep top 2 visually distinct actions, then re-sort chronologically
    let mut chosen_actions: Vec<VisualPlateau> = Vec::new();
    for cand in actions {
        if chosen_actions
            .iter()
            .all(|prev| rgb_distance(prev.mean_rgb, cand.mean_rgb) >= 22.0)
        {
            chosen_actions.push(cand);
            if chosen_actions.len() == 2 {
                break;
            }
        }
    }
    chosen_actions.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));

    // Build A (opening_proof: 0.9–1.8s), B (starting_state), C/D (actions), E (final_proof)
    let opener_start = sec_to_flicks(res_p.start_sec);
    let opener_len = sec_to_flicks((res_p.end_sec - res_p.start_sec).clamp(0.9, 1.5));
    let opener_end = (opener_start + opener_len).min(primary.duration.0);

    // Runner-up opener candidates (for creator replacement control!)
    let mut opener_alts = Vec::new();
    let alt1_start = (opener_start + sec_to_flicks(0.75)).min(primary.duration.0 - opener_len);
    if alt1_start > opener_start {
        opener_alts.push(RecipeCandidate {
            candidate_id: "alt-opener-1".into(),
            role: "opening_proof".into(),
            source_id: sid_str.clone(),
            start_flicks: alt1_start,
            end_flicks: (alt1_start + opener_len).min(primary.duration.0),
            score: 0.87,
            reason: "Slightly later frame of the verified working result.".into(),
            evidence: CandidateEvidence {
                audio_rms: res_p.mean_audio_rms,
                ..Default::default()
            },
        });
    }
    let alt2_start = (opener_start + sec_to_flicks(1.5)).min(primary.duration.0 - opener_len);
    if alt2_start > alt1_start {
        opener_alts.push(RecipeCandidate {
            candidate_id: "alt-opener-2".into(),
            role: "opening_proof".into(),
            source_id: sid_str.clone(),
            start_flicks: alt2_start,
            end_flicks: (alt2_start + opener_len).min(primary.duration.0),
            score: 0.83,
            reason: "Settled late frame of the working result.".into(),
            evidence: CandidateEvidence {
                audio_rms: res_p.mean_audio_rms,
                ..Default::default()
            },
        });
    }

    let b_len = (st_p.end_sec - st_p.start_sec).clamp(1.5, 2.5);
    let b_start = sec_to_flicks((st_p.end_sec - b_len).max(st_p.start_sec));
    let b_end = sec_to_flicks(
        (st_p.start_sec + b_len)
            .max(st_p.end_sec - 0.5)
            .min(st_p.end_sec),
    )
    .max(b_start + sec_to_flicks(1.5))
    .min(primary.duration.0);

    let e_start = sec_to_flicks(res_p.start_sec);
    let e_end = sec_to_flicks((res_p.start_sec + 4.5).min(res_p.end_sec)).min(primary.duration.0);

    let opener_label = options
        .hook_title
        .clone()
        .or_else(|| options.premise_line.clone())
        .unwrap_or_else(|| "Fixed result".into());

    let ocr_summary: Vec<String> = ocr_hits.into_iter().take(3).map(|(_, _, s)| s).collect();

    let mut slots = vec![
        PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-a".into(),
            role: "opening_proof".into(),
            label: Some(opener_label.clone()),
            source_id: sid_str.clone(),
            start_flicks: opener_start,
            end_flicks: opener_end,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: "Opens immediately on verified working outcome (1.5s proof).".into(),
            evidence: CandidateEvidence {
                ocr_hits: ocr_summary.clone(),
                audio_rms: res_p.mean_audio_rms,
                visual_delta: rgb_distance(st_p.mean_rgb, res_p.mean_rgb),
                ..Default::default()
            },
            alternatives: opener_alts,
        },
        PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-b".into(),
            role: "starting_state".into(),
            label: None,
            source_id: sid_str.clone(),
            start_flicks: b_start,
            end_flicks: b_end,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: "Cuts back to the initial failing/starting state.".into(),
            evidence: CandidateEvidence {
                audio_rms: st_p.mean_audio_rms,
                ..Default::default()
            },
            alternatives: vec![],
        },
    ];

    for (i, act) in chosen_actions.iter().enumerate() {
        let role = if i == 0 { "action_1" } else { "action_2" };
        let inst_id = if i == 0 { "inst-c" } else { "inst-d" };
        let a_start = sec_to_flicks(act.start_sec);
        let a_end = sec_to_flicks((act.start_sec + 4.0).min(act.end_sec)).min(primary.duration.0);
        slots.push(PlannedSlot {
            caption: None,
            cue: None,
            instance_id: inst_id.into(),
            role: role.into(),
            label: None,
            source_id: sid_str.clone(),
            start_flicks: a_start,
            end_flicks: a_end,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: format!(
                "Distinct real action #{} ({}visual state change).",
                i + 1,
                if act.has_click {
                    "contact click + "
                } else {
                    ""
                }
            ),
            evidence: CandidateEvidence {
                audio_rms: act.mean_audio_rms,
                visual_delta: rgb_distance(st_p.mean_rgb, act.mean_rgb),
                ..Default::default()
            },
            alternatives: vec![],
        });
    }

    slots.push(PlannedSlot {
        caption: None,        cue: None,
        instance_id: "inst-e".into(),
        role: "final_proof".into(),
        label: None, // Opener label is scoped to `inst-a` ONLY and must NOT reappear on `inst-e`!
        source_id: sid_str,
        start_flicks: e_start,
        end_flicks: e_end,
        edited_start_flicks: 0,
        edited_end_flicks: 0,
        reason: "Replays the verified working outcome long enough to read (without repeating opener label).".into(),
        evidence: CandidateEvidence {
            ocr_hits: ocr_summary,
            audio_rms: res_p.mean_audio_rms,
            visual_delta: rgb_distance(st_p.mean_rgb, res_p.mean_rgb),
            ..Default::default()
        },
        alternatives: vec![],
    });

    assign_edited_offsets(&mut slots);

    let (status, mode, fit_score, fit_reason, missing_roles, fallback_suggestion, warnings) =
        if chosen_actions.len() >= 2 {
            (
                PlanStatus::Ready,
                "result_first".to_string(),
                0.93,
                "Detected working outcome, failing start state, and two distinct real actions."
                    .to_string(),
                vec![],
                None,
                vec![],
            )
        } else if chosen_actions.len() == 1 {
            (
                PlanStatus::Fallback,
                "short_one_action".to_string(),
                0.72,
                "Found a verified outcome and starting state, but only one distinct intermediate action; offering an explicitly shorter 4-shot edit.".to_string(),
                vec!["action_2".to_string()],
                Some("Add a second distinct action or apply this shorter 1-action variation.".to_string()),
                vec!["Only one distinct intermediate action detected.".to_string()],
            )
        } else {
            (
                PlanStatus::Fallback,
                "chronological_fallback".to_string(),
                0.55,
                "Outcome state differs from start, but intermediate actions were not distinct; offering proof-to-result cut.".to_string(),
                vec!["action_1".to_string(), "action_2".to_string()],
                Some("Provide explicit action ranges or use Before → after.".to_string()),
                vec!["Intermediate action steps were not distinctly separable.".to_string()],
            )
        };

    let audio_policy = if options.mute_music {
        PlannedAudioPolicy::silent_voice_first()
    } else {
        PlannedAudioPolicy {
            music_library_id: Some("ambient_pulse".into()),
            muted: false,
            music_gain_db: -21.0,
            music_ducking_db: -12.0,
            accent_sfx_id: None,
            accent_at_edited_flicks: None,
            preserve_pause_spans: vec![],
            let_original_sound_through_instance: None,
        }
    };

    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status,
        fit_score,
        fit_reason,
        mode,
        missing_roles,
        fallback_suggestion,
        premise_line: Some(opener_label),
        slots,
        audio_policy,
        warnings,
    }
}

// ---------------------------------------------------------------------------
// Recipe 3: Before → after (`before_after`)
// ---------------------------------------------------------------------------
fn plan_before_after(
    doc: &Document,
    base_revision: u64,
    template: &VideoTemplate,
    plan_id: String,
    fingerprints: Vec<String>,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> ResolvedTemplatePlan {
    let sources = active_sources(doc);
    if sources.is_empty() {
        return needs_input_plan(
            plan_id,
            template,
            base_revision,
            fingerprints,
            vec!["before_state", "after_state"],
            "Import footage showing both a 'before' state and an 'after' state.",
        );
    }

    let cache_dir = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(crate::tools::default_cache_root)
        .unwrap_or_else(|| std::env::temp_dir().join("ugli-audio-library"));
    let sfx_offset_ms = measure_sfx_transient_offset_ms("sfx_pop", &cache_dir);

    // Case A: Single source containing a visible state transition / contact snap
    if sources.len() == 1 {
        let src = sources[0];
        let sid_str = src.id.as_uuid().to_string();
        let samples = probe_source_samples(src, ctx);
        let dur_sec = flicks_to_sec(src.duration.0);

        // Find the sharpest center change while border/anchor stays comparable
        let mut best_change: Option<(usize, f64, f64)> = None;
        for i in 2..samples.len().saturating_sub(2) {
            let prev = &samples[i - 2];
            let next = &samples[i + 1];
            let center_delta = rgb_distance(prev.center_rgb, next.center_rgb);
            let border_delta = rgb_distance(prev.border_rgb, next.border_rgb);
            let transient_bonus = if samples[i].audio_peak > 0.35 {
                18.0
            } else {
                0.0
            };
            let score = center_delta + transient_bonus - border_delta * 0.5;
            if center_delta >= 28.0 && best_change.is_none_or(|b| score > b.1) {
                best_change = Some((i, score, border_delta));
            }
        }

        if let Some((idx, _score, border_delta)) = best_change {
            let change_sec = samples[idx].time_sec;
            let anchor_sim = (1.0 - (border_delta / 180.0)).clamp(0.0, 1.0);
            let before_start = sec_to_flicks((change_sec - 2.6).max(0.0));
            let before_end = sec_to_flicks(change_sec);
            let after_start = sec_to_flicks((change_sec + 0.12).min(dur_sec - 1.0).max(change_sec));
            let after_end = sec_to_flicks((change_sec + 4.2).min(dur_sec));

            let mut before_alts = Vec::new();
            let tight_start = sec_to_flicks((change_sec - 1.8).max(0.0));
            if tight_start > before_start && before_end > tight_start {
                before_alts.push(RecipeCandidate {
                    candidate_id: "alt-before-tight".into(),
                    role: "before_state".into(),
                    source_id: sid_str.clone(),
                    start_flicks: tight_start,
                    end_flicks: before_end,
                    score: 0.85,
                    reason: "Tighter 1.8s lead-in straight to the contact frame.".into(),
                    evidence: CandidateEvidence {
                        anchor_similarity: Some(anchor_sim),
                        click_at_flicks: Some(before_end),
                        ..Default::default()
                    },
                });
            }
            if before_start > sec_to_flicks(0.6) {
                let early_end = sec_to_flicks(2.6).min(before_end);
                if early_end > 0 {
                    before_alts.push(RecipeCandidate {
                        candidate_id: "alt-before-early".into(),
                        role: "before_state".into(),
                        source_id: sid_str.clone(),
                        start_flicks: 0,
                        end_flicks: early_end,
                        score: 0.80,
                        reason: "Earlier establishing frame from clip start.".into(),
                        evidence: CandidateEvidence {
                            anchor_similarity: Some(anchor_sim),
                            ..Default::default()
                        },
                    });
                }
            }

            let mut slots = vec![
                PlannedSlot {
                    caption: None,
                    cue: None,
                    instance_id: "inst-before".into(),
                    role: "before_state".into(),
                    label: Some("Before".into()),
                    source_id: sid_str.clone(),
                    start_flicks: before_start,
                    end_flicks: before_end,
                    edited_start_flicks: 0,
                    edited_end_flicks: 0,
                    reason: "Established 'before' state (2.6s) leading directly to contact frame."
                        .into(),
                    evidence: CandidateEvidence {
                        anchor_similarity: Some(anchor_sim),
                        click_at_flicks: Some(before_end),
                        ..Default::default()
                    },
                    alternatives: before_alts,
                },
                PlannedSlot {
                    caption: None,
                    cue: None,
                    instance_id: "inst-after".into(),
                    role: "after_state".into(),
                    label: Some("After".into()),
                    source_id: sid_str,
                    start_flicks: after_start,
                    end_flicks: after_end,
                    edited_start_flicks: 0,
                    edited_end_flicks: 0,
                    reason: "Held 'after' state (~4s) immediately following the visible change."
                        .into(),
                    evidence: CandidateEvidence {
                        anchor_similarity: Some(anchor_sim),
                        ..Default::default()
                    },
                    alternatives: vec![],
                },
            ];
            assign_edited_offsets(&mut slots);
            let cut_edited = slots[0].edited_end_flicks;
            let accent_start = (cut_edited - (sfx_offset_ms * FLICKS_PER_SECOND / 1000)).max(0);
            let audio_policy = PlannedAudioPolicy {
                music_library_id: if options.mute_music {
                    None
                } else {
                    Some("lofi_drift".into())
                },
                muted: options.mute_music,
                music_gain_db: -21.0,
                music_ducking_db: -10.0,
                accent_sfx_id: Some("sfx_pop".into()),
                accent_at_edited_flicks: Some(accent_start),
                preserve_pause_spans: vec![],
                let_original_sound_through_instance: None,
            };
            return ResolvedTemplatePlan {
                plan_id,
                template_id: template.id.clone(),
                template_name: template.name.clone(),
                recipe_version: template.recipe_version.clone(),
                base_revision,
                base_version_id: None,
                media_fingerprints: fingerprints,
                status: PlanStatus::Ready,
                fit_score: (0.75 + anchor_sim * 0.20).min(0.96),
                fit_reason: format!(
                    "Matched comparable before/after states (anchor similarity {:.0}%) and placed the cut + transient accent on the visible change at {:.2}s.",
                    anchor_sim * 100.0,
                    change_sec
                ),
                mode: "matched_pair".into(),
                missing_roles: vec![],
                fallback_suggestion: None,
                premise_line: options.premise_line.clone(),
                slots,
                audio_policy,
                warnings: vec![],
            };
        }

        // Only one static state -> NeedsInput returning missing after_state!
        return needs_input_plan(
            plan_id,
            template,
            base_revision,
            fingerprints,
            vec!["after_state"],
            "Only one state was detected in this clip. Add an 'after' shot or choose a different recipe.",
        );
    }

    // Case B: Two or more clips -> compare orientation/aspect ratio & border visual anchor
    let before_src = sources[0];
    let after_src = sources[sources.len() - 1];
    let aspect_a = before_src.display_width as f64 / before_src.display_height.max(1) as f64;
    let aspect_b = after_src.display_width as f64 / after_src.display_height.max(1) as f64;
    let orientation_mismatch = (aspect_a > 1.05 && aspect_b < 0.95)
        || (aspect_a < 0.95 && aspect_b > 1.05)
        || (aspect_a - aspect_b).abs() > 0.45;

    let samples_a = probe_source_samples(before_src, ctx);
    let samples_b = probe_source_samples(after_src, ctx);
    let border_delta = match (samples_a.first(), samples_b.first()) {
        (Some(a), Some(b)) => rgb_distance(a.border_rgb, b.border_rgb),
        _ => 0.0,
    };
    let anchor_sim = if orientation_mismatch {
        0.25
    } else {
        (1.0 - (border_delta / 180.0)).clamp(0.0, 1.0)
    };

    let before_end = sec_to_flicks(2.8).min(before_src.duration.0);
    let after_end = sec_to_flicks(4.0).min(after_src.duration.0);
    let mut multi_before_alts = Vec::new();
    let alt_start =
        sec_to_flicks(1.2).min(before_src.duration.0.saturating_sub(sec_to_flicks(1.8)));
    if alt_start > 0 && before_src.duration.0 >= sec_to_flicks(3.2) {
        multi_before_alts.push(RecipeCandidate {
            candidate_id: "alt-before-mid".into(),
            role: "before_state".into(),
            source_id: before_src.id.as_uuid().to_string(),
            start_flicks: alt_start,
            end_flicks: (alt_start + sec_to_flicks(2.4)).min(before_src.duration.0),
            score: 0.82,
            reason: "Mid-clip opening window from the 'before' clip.".into(),
            evidence: CandidateEvidence {
                anchor_similarity: Some(anchor_sim),
                ..Default::default()
            },
        });
    }
    let mut slots = vec![
        PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-before".into(),
            role: "before_state".into(),
            label: Some("Before".into()),
            source_id: before_src.id.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: before_end,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: "First clip established as 'before' state.".into(),
            evidence: CandidateEvidence {
                anchor_similarity: Some(anchor_sim),
                ..Default::default()
            },
            alternatives: multi_before_alts,
        },
        PlannedSlot {
            caption: None,
            cue: None,
            instance_id: "inst-after".into(),
            role: "after_state".into(),
            label: Some("After".into()),
            source_id: after_src.id.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: after_end,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: "Second clip held as 'after' state.".into(),
            evidence: CandidateEvidence {
                anchor_similarity: Some(anchor_sim),
                ..Default::default()
            },
            alternatives: vec![],
        },
    ];
    assign_edited_offsets(&mut slots);
    let cut_edited = slots[0].edited_end_flicks;
    let accent_start = (cut_edited - (sfx_offset_ms * FLICKS_PER_SECOND / 1000)).max(0);

    let (status, mode, fit_score, fit_reason, fallback, warnings) = if orientation_mismatch
        || anchor_sim < 0.55
    {
        (
                PlanStatus::Fallback,
                "sequential_fallback".to_string(),
                0.52,
                "Before and after shots have mismatched framing/orientation; offering an explicitly labeled sequential comparison instead of a fake match-cut.".to_string(),
                Some("Use this explicitly labeled sequential comparison or replace with matched framing.".to_string()),
                vec!["Framing/orientation mismatch between before and after shots.".to_string()],
            )
    } else {
        (
            PlanStatus::Ready,
            "matched_pair".to_string(),
            (0.76 + anchor_sim * 0.20).min(0.96),
            format!(
                "Comparable before/after clips matched (anchor similarity {:.0}%).",
                anchor_sim * 100.0
            ),
            None,
            vec![],
        )
    };

    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status,
        fit_score,
        fit_reason,
        mode,
        missing_roles: vec![],
        fallback_suggestion: fallback,
        premise_line: options.premise_line.clone(),
        slots,
        audio_policy: PlannedAudioPolicy {
            music_library_id: if options.mute_music {
                None
            } else {
                Some("lofi_drift".into())
            },
            muted: options.mute_music,
            music_gain_db: -21.0,
            music_ducking_db: -10.0,
            accent_sfx_id: Some("sfx_pop".into()),
            accent_at_edited_flicks: Some(accent_start),
            preserve_pause_spans: vec![],
            let_original_sound_through_instance: None,
        },
        warnings,
    }
}

// ---------------------------------------------------------------------------
// Recipe 4 (Seasonal Beta): My month in moments (`month_in_moments`)
// ---------------------------------------------------------------------------
fn plan_month_in_moments(
    doc: &Document,
    base_revision: u64,
    template: &VideoTemplate,
    plan_id: String,
    fingerprints: Vec<String>,
    options: &PlanRequestOptions,
    _ctx: &ToolContext<'_>,
) -> ResolvedTemplatePlan {
    let sources = active_sources(doc);
    if sources.len() < 4 {
        return needs_input_plan(
            plan_id,
            template,
            base_revision,
            fingerprints,
            vec!["four_distinct_moments"],
            &format!(
                "My month in moments needs at least 4 distinct moments (found {}). Add {} more clips or use One line, one moment.",
                sources.len(),
                4usize.saturating_sub(sources.len())
            ),
        );
    }

    // Assess asset-level date provenance:
    // Creator-supplied `moment_dates` > trustworthy distinct `source.creation_time` > undated montage fallback.
    let mut dated_entries: Vec<(&Source, Option<String>, String)> = Vec::new();
    let mut raw_creation_times: Vec<i64> = Vec::new();
    for src in &sources {
        let sid = src.id.as_uuid().to_string();
        if let Some(manual) = options.moment_dates.get(&sid) {
            dated_entries.push((src, Some(manual.clone()), "creator_supplied".into()));
        } else if let Some(ct) = src.creation_time {
            raw_creation_times.push(ct.timestamp());
            dated_entries.push((
                src,
                Some(ct.format("%b %d").to_string()),
                "media_metadata".into(),
            ));
        } else {
            dated_entries.push((src, None, "missing".into()));
        }
    }

    let dates_suspicious = if !options.moment_dates.is_empty() {
        false
    } else if raw_creation_times.len() < sources.len() {
        true
    } else {
        // If all creation_time stamps fall within 60 seconds of each other, they likely reflect batch export time!
        let min_ts = raw_creation_times.iter().copied().min().unwrap_or(0);
        let max_ts = raw_creation_times.iter().copied().max().unwrap_or(0);
        (max_ts - min_ts) < 3600
    };

    let use_undated = options.mode.as_deref() == Some("undated_montage") || dates_suspicious;
    if !use_undated {
        dated_entries.sort_by(|a, b| {
            a.0.creation_time
                .cmp(&b.0.creation_time)
                .then_with(|| a.0.order.cmp(&b.0.order))
        });
    }

    // Musical phrase duration from `upbeat_creator` (124 BPM -> ~1.935s per 4-beat bar)
    let phrase_sec = builtin_audio_library()
        .into_iter()
        .find(|t| t.id == "upbeat_creator")
        .and_then(|t| t.bpm)
        .map(|bpm| (4.0 * 60.0) / f64::from(bpm))
        .unwrap_or(2.0);

    let count = dated_entries.len().min(8);
    let mut slots = Vec::with_capacity(count);
    for (idx, (src, label_opt, prov)) in dated_entries.into_iter().take(count).enumerate() {
        let is_last = idx + 1 == count;
        let desired_sec = if is_last {
            (phrase_sec * 1.5).clamp(2.5, 4.0)
        } else {
            phrase_sec.clamp(1.6, 2.8)
        };
        let dur_flicks = sec_to_flicks(desired_sec).min(src.duration.0);
        slots.push(PlannedSlot {
            caption: None,
            cue: None,
            instance_id: format!("inst-moment-{}", idx + 1),
            role: if idx == 0 {
                "opening_moment".into()
            } else if is_last {
                "closing_moment".into()
            } else {
                format!("moment_{}", idx + 1)
            },
            label: if use_undated { None } else { label_opt },
            source_id: src.id.as_uuid().to_string(),
            start_flicks: 0,
            end_flicks: dur_flicks,
            edited_start_flicks: 0,
            edited_end_flicks: 0,
            reason: if is_last {
                "Held final scene longer on musical phrase boundary.".into()
            } else {
                "Cut on 4-beat musical phrase boundary.".into()
            },
            evidence: CandidateEvidence {
                date_provenance: Some(prov),
                ..Default::default()
            },
            alternatives: vec![],
        });
    }
    assign_edited_offsets(&mut slots);

    // Let one piece of original sound through (middle moment)
    let sound_through = slots.get(slots.len() / 2).map(|s| s.instance_id.clone());

    let (status, mode, warnings, fit_reason) = if use_undated {
        (
            PlanStatus::Fallback,
            "undated_montage".to_string(),
            vec!["Capture dates were missing or clustered like export timestamps; switched to an undated montage.".to_string()],
            "Built an undated musical montage from distinct moments (supply custom dates to enable calendar labels).".to_string(),
        )
    } else {
        (
            PlanStatus::Ready,
            "dated_montage".to_string(),
            vec![],
            format!(
                "Ordered {} verified dated moments chronologically on musical phrase cuts.",
                slots.len()
            ),
        )
    };

    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status,
        fit_score: if use_undated { 0.74 } else { 0.90 },
        fit_reason,
        mode,
        missing_roles: vec![],
        fallback_suggestion: if use_undated {
            Some(
                "Provide `momentDates` to add calendar labels, or apply as an undated montage."
                    .into(),
            )
        } else {
            None
        },
        premise_line: options.premise_line.clone(),
        slots,
        audio_policy: PlannedAudioPolicy {
            music_library_id: if options.mute_music {
                None
            } else {
                Some("upbeat_creator".into())
            },
            muted: options.mute_music,
            music_gain_db: -16.5,
            music_ducking_db: -11.0,
            accent_sfx_id: None,
            accent_at_edited_flicks: None,
            preserve_pause_spans: vec![],
            let_original_sound_through_instance: sound_through,
        },
        warnings,
    }
}

fn needs_input_plan(
    plan_id: String,
    template: &VideoTemplate,
    base_revision: u64,
    fingerprints: Vec<String>,
    missing: Vec<&str>,
    suggestion: &str,
) -> ResolvedTemplatePlan {
    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints: fingerprints,
        status: PlanStatus::NeedsInput,
        fit_score: 0.0,
        fit_reason: suggestion.to_string(),
        mode: "needs_input".into(),
        missing_roles: missing.into_iter().map(String::from).collect(),
        fallback_suggestion: Some(suggestion.to_string()),
        premise_line: None,
        slots: vec![],
        audio_policy: PlannedAudioPolicy::silent_voice_first(),
        warnings: vec![suggestion.to_string()],
    }
}

fn derive_premise_from_words(words: &[String], fallback: &str) -> String {
    let picked: Vec<&str> = words
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .take(7)
        .collect();
    if picked.len() >= 3 {
        let mut s = picked.join(" ");
        if s.chars().count() > 48 {
            s = s
                .chars()
                .take(45)
                .collect::<String>()
                .trim_end()
                .to_string()
                + "…";
        }
        s
    } else {
        fallback.to_string()
    }
}

/// Ensure legacy `TemplateCategory` stays referenced cleanly.
#[allow(dead_code)]
fn _category_anchor(_: TemplateCategory) {}

/// Generate a fresh unique instance ID when inserting a manual slot revision.
pub fn new_instance_id(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::now_v7().to_string()[..8])
}

/// Locate the bundled `RecipeSamples` directory containing locally bundled 9:16 sample MP4s
/// and `manifest.json` bound to recipe versions.
pub fn resolve_recipe_samples_dir(ctx: &ToolContext<'_>) -> Option<PathBuf> {
    if let Some(res) = ctx.resources {
        let p = res.join("RecipeSamples");
        if p.join("manifest.json").is_file() {
            return Some(p);
        }
    }
    if let Ok(raw) = std::env::var("UGLI_RESOURCES_DIR") {
        let p = PathBuf::from(raw).join("RecipeSamples");
        if p.join("manifest.json").is_file() {
            return Some(p);
        }
    }
    if let Ok(raw) = std::env::var("UGLI_MOVIE_WORKER_PATH") {
        let worker = PathBuf::from(raw);
        for anc in worker.ancestors().take(4) {
            let p = anc.join("Resources/RecipeSamples");
            if p.join("manifest.json").is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(6) {
            {
                let rel = "Resources/RecipeSamples";
                let p = anc.join(rel);
                if p.join("manifest.json").is_file() {
                    return Some(p);
                }
            }
        }
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../resources/RecipeSamples");
    if dev.join("manifest.json").is_file() {
        return Some(dev);
    }
    None
}

/// Return bundled playable sample preview metadata (`path`, `thumbnailPath`, `recipeVersion`,
/// `durationSec`, `sha256`, `summary`, `openingOptions`, `beats`) for a launch recipe ID.
pub fn sample_preview_for_template(
    template_id: &str,
    ctx: &ToolContext<'_>,
) -> Option<serde_json::Value> {
    let dir = resolve_recipe_samples_dir(ctx)?;
    let raw = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let samples = manifest.get("samples")?.as_array()?;
    let item = samples
        .iter()
        .find(|s| s.get("templateId").and_then(|v| v.as_str()) == Some(template_id))?;
    let file_name = item.get("fileName")?.as_str()?;
    let mp4_path = dir.join(file_name);
    if !mp4_path.is_file() {
        return None;
    }
    let mut out = item.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert(
            "path".into(),
            serde_json::Value::String(mp4_path.to_string_lossy().into_owned()),
        );
        if let Some(thumb) = item.get("thumbnailFileName").and_then(|v| v.as_str()) {
            let tp = dir.join(thumb);
            if tp.is_file() {
                obj.insert(
                    "thumbnailPath".into(),
                    serde_json::Value::String(tp.to_string_lossy().into_owned()),
                );
            }
        }
    }
    Some(out)
}

/// Render a compact, genuinely playable 9:16 (540x960) read-only preview MP4 for a resolved
/// template plan into the project cache without mutating the document or `.ugli` package.
pub fn render_plan_preview_mp4(
    doc: &Document,
    plan: &ResolvedTemplatePlan,
    ctx: &ToolContext<'_>,
) -> Result<PathBuf, String> {
    validate_plan_for_document(plan, doc)?;
    if super::reel_styles::is_clip_style(&plan.template_id) {
        return super::reel_styles::preview(doc, plan, ctx);
    }
    let ffmpeg = find_ffmpeg(ctx)
        .ok_or_else(|| "FFmpeg binary not found to render template preview.".to_string())?;
    let cache_root = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(crate::tools::default_cache_root)
        .unwrap_or_else(|| std::env::temp_dir().join("ugli-preview-cache"));
    let preview_dir = cache_root
        .join(doc.project.id.as_uuid().to_string())
        .join("template_previews");
    std::fs::create_dir_all(&preview_dir)
        .map_err(|e| format!("Failed to create preview cache dir: {e}"))?;
    let safe_id: String = plan
        .plan_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out_path = preview_dir.join(format!("{safe_id}.mp4"));
    if out_path
        .metadata()
        .map(|m| m.is_file() && m.len() > 2048)
        .unwrap_or(false)
    {
        return Ok(out_path);
    }

    let tmp_path = preview_dir.join(format!("{safe_id}.tmp-{}.mp4", Uuid::now_v7()));
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);

    // Deduplicate source file inputs while preserving exact occurrence order in filtergraph
    let mut source_input_idx: HashMap<String, usize> = HashMap::new();
    let mut ordered_sources: Vec<&Source> = Vec::new();
    for slot in &plan.slots {
        let src = find_source(doc, &slot.source_id)
            .ok_or_else(|| format!("Source `{}` not found.", slot.source_id))?;
        if !src.local_path().is_some_and(std::path::Path::is_file) {
            return Err(format!(
                "Source media missing on disk: {}",
                src.path.display()
            ));
        }
        if !source_input_idx.contains_key(&slot.source_id) {
            let idx = ordered_sources.len();
            source_input_idx.insert(slot.source_id.clone(), idx);
            ordered_sources.push(src);
            cmd.args(["-i", &src.path.to_string_lossy()]);
        }
    }

    let mut vf_parts: Vec<String> = Vec::new();
    let mut v_concat_inputs = String::new();
    let mut a_concat_inputs = String::new();
    for (i, slot) in plan.slots.iter().enumerate() {
        let in_idx = source_input_idx[&slot.source_id];
        let src = ordered_sources[in_idx];
        let start_s = flicks_to_sec(slot.start_flicks);
        let end_s = flicks_to_sec(slot.end_flicks);
        let dur_s = (end_s - start_s).max(0.05);
        vf_parts.push(format!(
            "[{in_idx}:v]trim=start={start_s:.4}:end={end_s:.4},setpts=PTS-STARTPTS,fps=30,scale=540:960:force_original_aspect_ratio=increase,crop=540:960,setsar=1[v{i}]"
        ));
        if src.has_audio {
            vf_parts.push(format!(
                "[{in_idx}:a]atrim=start={start_s:.4}:end={end_s:.4},asetpts=PTS-STARTPTS,aresample=48000,aformat=channel_layouts=stereo[a{i}]"
            ));
        } else {
            vf_parts.push(format!(
                "anullsrc=r=48000:cl=stereo,atrim=duration={dur_s:.4},asetpts=PTS-STARTPTS[a{i}]"
            ));
        }
        v_concat_inputs.push_str(&format!("[v{i}]"));
        a_concat_inputs.push_str(&format!("[a{i}]"));
    }

    let n = plan.slots.len();
    vf_parts.push(format!("{v_concat_inputs}concat=n={n}:v=1:a=0[vout]"));
    vf_parts.push(format!("{a_concat_inputs}concat=n={n}:v=0:a=1[aout]"));
    let filter_complex = vf_parts.join(";");
    let encoder = crate::export::runner::probe_best_h264_encoder(&ffmpeg);

    cmd.args([
        "-filter_complex",
        &filter_complex,
        "-map",
        "[vout]",
        "-map",
        "[aout]",
        "-c:v",
        &encoder.codec,
    ])
    .args(&encoder.extra_args)
    .args([
        "-b:v",
        "450k",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-ar",
        "48000",
    ])
    .arg(&tmp_path);

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to spawn ffmpeg preview render: {e}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Preview render failed: {}", stderr.trim()));
    }
    std::fs::rename(&tmp_path, &out_path)
        .map_err(|e| format!("Failed to finalize preview file: {e}"))?;
    Ok(out_path)
}
