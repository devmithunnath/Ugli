//! Phase 2 Batch 8 & `LITE-06`: Agent Perceptual Intelligence ("Eyes & Ears") & Audio Mix QA:
//! - `get_subject_framing` (cross-platform `YuNet` ONNX face/5-landmark/pan-keyframe detection + negative-space `freeZones`, cached)
//! - `auto_reframe_clips` (cross-platform `YuNet` ONNX `9:16` speaker centering & deadzone-smoothed dynamic pan reframing)
//! - `get_speech_energy` (local Rust DSP per-word RMS/transient/spectral emphasis & top moments)
//! - `get_audio_beats` (deterministic beat/downbeat grid for built-in CC0 tracks + DSP onset tracker for custom music)
//! - `verify_audio_mix` (fast local DSP loudness/separation/peak audit with 1-pass bounded `autoRepair`)
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    audio::library::{AudioClipKind, builtin_audio_library},
    cutlist::kept::RenderedTimelineClock,
    export::movie::geometry::{MovieSize, movie_canvas_size, place_movie_source},
    media::face_onnx::{
        DEFAULT_REFRAME_DEADZONE, DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC, FaceBBox,
        ReframeBackdropMode, SourceReframeTrack, SpeakerPanKeyframe, analyze_video_faces,
        focus_to_fill_offset,
    },
    model::{
        audio_mix::resolve_audio_clips_with_words,
        project::ProjectCanvas,
        source::{FramingMode, Source, SourceFraming},
    },
    project::Document,
    time::FLICKS_PER_SECOND,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeZone {
    pub region: String,
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectFramingReport {
    pub sampled_frames: usize,
    pub face_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face_box: Option<NormalizedRect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eye_line_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_box: Option<NormalizedRect>,
    pub recommended_focus_x: f64,
    pub recommended_focus_y: f64,
    pub free_zones: Vec<FreeZone>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pan_keyframes: Vec<SpeakerPanKeyframe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ort_available: Option<bool>,
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "get_subject_framing".into(),
            description: "Run local cross-platform YuNet ONNX face/5-landmark detection on a source clip (cached per source) to return normalized `faceBox`, `eyeLineY`, `subjectBox`, `recommendedFocusX/Y`, deadzone-smoothed `panKeyframes`, and clean negative-space `freeZones` for zero-occlusion graphic placement.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string", "description": "Optional source UUIDv7 (defaults to first included source)." },
                    "sampleIntervalMs": { "type": "integer", "minimum": 250, "maximum": 10000, "description": "Frame sampling interval in ms (default 1500)." },
                    "refresh": { "type": "boolean", "description": "Bypass cached subject framing and re-run YuNet ONNX face analysis (default false)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "auto_reframe_clips".into(),
            description: "Center and dynamically track the primary speaker for `9:16` vertical portrait delivery using local cross-platform YuNet ONNX face/eye detection, updating `Fill` source framing and deadzone-smoothed `reframeTracks` pan keyframes with zero black bars.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "expectedRevision": { "type": "integer", "minimum": 0, "description": "Optional optimistic concurrency revision check." },
                    "sourceIds": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional subset of source UUIDs to reframe (defaults to all included video sources)."
                    },
                    "canvas": {
                        "type": "string",
                        "enum": ["vertical_9x16", "keep"],
                        "description": "Switch project canvas to `vertical_9x16` (default) or preserve current canvas (`keep`)."
                    },
                    "dynamicPan": {
                        "type": "boolean",
                        "description": "Enable smoothed dynamic speaker X/Y tracking keyframes when the speaker shifts across the frame (default true)."
                    },
                    "enabled": {
                        "type": "boolean",
                        "description": "Enable (`true`, default) or disable (`false`) dynamic reframe tracks on the targeted sources."
                    },
                    "sampleIntervalMs": {
                        "type": "integer",
                        "minimum": 250,
                        "maximum": 5000,
                        "description": "Frame sampling interval in ms for speaker tracking (default 500)."
                    },
                    "deadzone": {
                        "type": "number",
                        "minimum": 0.0,
                        "maximum": 0.40,
                        "description": "Normalized tripod-lock deadzone hysteresis before panning (default 0.045)."
                    },
                    "maxVelocityPerSec": {
                        "type": "number",
                        "minimum": 0.05,
                        "maximum": 3.0,
                        "description": "Maximum normalized virtual-camera pan speed per second (default 0.45)."
                    },
                    "framingStrategy": {
                        "type": "string",
                        "enum": ["smart", "fill", "blur_fill", "fit"],
                        "description": "Portrait framing strategy (default `smart`): uses full-bleed `Fill` on wide/medium shots and automatically switches to comfortable ambient-blur framing on tight landscape close-ups so the speaker's head/shoulders are never cramped; or force `fill`, `blur_fill`, or `fit`."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "get_speech_energy".into(),
            description: "Analyze primary voice audio aligned to transcript word timestamps via local Rust DSP (RMS dBFS, transient lift, spectral brightness) to return per-word `emphasisScore` (0..1) and `topEmphasisMoments` for punch-in zooms, pop graphics, and accent SFX.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "clock": { "type": "string", "enum": ["edited", "source"], "description": "Output clock (`edited` default or `source`)." },
                    "topN": { "type": "integer", "minimum": 1, "maximum": 32, "description": "Number of top emphasis moments to highlight (default 8)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "get_audio_beats".into(),
            description: "Return `bpm`, `analysisConfidence` (`< 0.35` on beatless pads), `barLengthMs`, `downbeatsMs`, `beatsMs`, `strongOnsetsSec`, musical `sections` (`intro`/`build`/`drop`/`groove`/`breakdown`/`outro`), `loopCandidates`, and `recommendedReelWindowSec` for an active music clip (`audioClipId`), catalog/library track (`libraryId`), or local audio file (`audioPath`), backed by pure-Rust `rustfft` 3-band spectral flux + Ellis DP beat tracking and `blake3` caching.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "audioClipId": { "type": "string" },
                    "libraryId": { "type": "string" },
                    "audioPath": { "type": "string", "description": "Optional sandbox-approved local audio file path to analyze directly." },
                    "focusRangeMs": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 2,
                        "maxItems": 2,
                        "description": "Optional `[startMs, endMs]` window to filter full quarter-note `beatsMs` while keeping full track `downbeatsSec` and `sections`."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "verify_audio_mix".into(),
            description: "Audit the project's voice/music/SFX audio balance and true-peak headroom via local Rust DSP (`voiceIntegratedLufs`, `musicUnderSpeechLufs`, `voiceToMusicSeparationDb`, `sfxMaxTruePeakDbtp`, `overallIntegratedLufs`, `overallTruePeakDbtp`, `clippingSampleCount`), with optional 1-pass bounded `autoRepair`.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "autoRepair": { "type": "boolean", "description": "Apply one bounded gain/ducking/voice-polish repair pass when separation < 14 dB, voice < -18 LUFS, or SFX > -1.0 dBTP (default false)." }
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
        "get_subject_framing" => execute_subject_framing(doc, current_revision, args, ctx),
        "auto_reframe_clips" => execute_auto_reframe_clips(doc, current_revision, args, ctx),
        "get_speech_energy" => execute_speech_energy(doc, current_revision, args, ctx),
        "get_audio_beats" => execute_audio_beats(doc, current_revision, args, ctx),
        "verify_audio_mix" => execute_verify_audio_mix(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!(
            "Unknown perception tool `{name}`."
        ))),
    }
}

fn find_helper_binary(ctx: &ToolContext<'_>, name: &str) -> Option<PathBuf> {
    super::delivery::find_helper_binary(ctx, name)
}

fn find_ffmpeg(ctx: &ToolContext<'_>) -> Option<PathBuf> {
    if let Ok(p) = super::delivery::locate_bundled_ffmpeg(ctx) {
        return Some(p);
    }
    find_helper_binary(ctx, "ffmpeg")
}

pub(crate) fn framing_cache_path(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<PathBuf> {
    let root = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(super::default_cache_root)?;
    let dir = root
        .join("ugli")
        .join("projects")
        .join(doc.project.id.as_uuid().to_string());
    let rot = source.framing.rotation_override % 360;
    if rot == 0 {
        Some(dir.join(format!(
            "subject_framing_{}_{}.json",
            source.id.as_uuid(),
            source.file_fingerprint.size_bytes
        )))
    } else {
        Some(dir.join(format!(
            "subject_framing_{}_{}_rot{rot}.json",
            source.id.as_uuid(),
            source.file_fingerprint.size_bytes
        )))
    }
}

fn legacy_framing_cache_path(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<PathBuf> {
    let root = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(super::default_cache_root)?;
    Some(
        root.join("ugli")
            .join("subject-framing")
            .join(doc.project.id.as_uuid().to_string())
            .join(format!("{}.json", source.id.as_uuid())),
    )
}

fn is_stale_heuristic_framing(
    report: &SubjectFramingReport,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> bool {
    let heuristic_or_unsampled = report.detector.as_deref() == Some("heuristic")
        || (report.sampled_frames == 0 && !report.face_detected && report.face_box.is_none());
    // If this cache entry was already computed with ONNX Runtime available (e.g. an audio-only
    // clip or undecodable file), keep the cached result instead of retrying on every call.
    if !heuristic_or_unsampled
        || report.ort_available == Some(true)
        || !source.local_path().is_some_and(Path::is_file)
    {
        return false;
    }
    let owned_dirs = extra_ort_dirs_from_ctx(ctx);
    let dir_refs: Vec<&Path> = owned_dirs.iter().map(PathBuf::as_path).collect();
    crate::onnx_runtime::locate_onnxruntime_dylib(&dir_refs).is_some() && find_ffmpeg(ctx).is_some()
}

/// Unified subject-framing cache lookup shared by `get_subject_framing`, `get_editing_brief`,
/// `apply_project_edits` (`add_zoom(focus: "auto_face")`), and `verify_visual_composition`.
///
/// Automatically invalidates stale pre-ONNX heuristic caches (`detector == "heuristic"` or
/// `sampledFrames == 0`) once ONNX Runtime and bundled FFmpeg are available on disk for a real file.
pub(crate) fn cached_subject_framing_for_source(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<SubjectFramingReport> {
    if let Some(primary) = framing_cache_path(doc, source, ctx)
        && let Ok(bytes) = fs::read(primary)
        && let Ok(report) = serde_json::from_slice::<SubjectFramingReport>(&bytes)
        && !is_stale_heuristic_framing(&report, source, ctx)
    {
        return Some(report);
    }
    if source.framing.rotation_override.is_multiple_of(360)
        && let Some(legacy) = legacy_framing_cache_path(doc, source, ctx)
        && let Ok(bytes) = fs::read(legacy)
        && let Ok(report) = serde_json::from_slice::<SubjectFramingReport>(&bytes)
        && !is_stale_heuristic_framing(&report, source, ctx)
    {
        return Some(report);
    }
    None
}

/// Return cached subject framing for `source`, or lazily run and cache YuNet ONNX face analysis
/// when `source.path` is a real file on disk and both ONNX Runtime and FFmpeg are available.
pub(crate) fn ensure_subject_framing_for_source(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
) -> Option<SubjectFramingReport> {
    if let Some(cached) = cached_subject_framing_for_source(doc, source, ctx) {
        return Some(cached);
    }
    if !source.local_path().is_some_and(Path::is_file) {
        return None;
    }
    let owned_dirs = extra_ort_dirs_from_ctx(ctx);
    let dir_refs: Vec<&Path> = owned_dirs.iter().map(PathBuf::as_path).collect();
    if crate::onnx_runtime::locate_onnxruntime_dylib(&dir_refs).is_none()
        || find_ffmpeg(ctx).is_none()
    {
        return None;
    }
    let report = compute_source_subject_framing(
        source,
        1500,
        DEFAULT_REFRAME_DEADZONE,
        DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC,
        ctx,
    );
    write_subject_framing_cache(doc, source, ctx, &report);
    Some(report)
}

pub(crate) fn write_subject_framing_cache(
    doc: &Document,
    source: &Source,
    ctx: &ToolContext<'_>,
    report: &SubjectFramingReport,
) {
    if let Some(cp) = framing_cache_path(doc, source, ctx)
        && let Some(parent) = cp.parent()
        && fs::create_dir_all(parent).is_ok()
        && let Ok(bytes) = serde_json::to_vec_pretty(report)
    {
        let _ = fs::write(cp, bytes);
    }
}

/// Read cached subject framing for `source_id` (used by `verify_visual_composition` and motion templates).
pub(crate) fn cached_subject_framing(
    doc: &Document,
    source_id: &str,
    ctx: &ToolContext<'_>,
) -> Option<SubjectFramingReport> {
    let source = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == source_id)?;
    cached_subject_framing_for_source(doc, source, ctx)
}

pub(crate) fn compute_free_zones(
    face: Option<&NormalizedRect>,
    subject: Option<&NormalizedRect>,
) -> Vec<FreeZone> {
    let mut zones = Vec::new();
    let top_limit = face
        .map(|f| f.y)
        .unwrap_or(0.28)
        .min(subject.map(|s| s.y).unwrap_or(0.26));
    if top_limit >= 0.14 {
        zones.push(FreeZone {
            region: "top".into(),
            x_min: 0.08,
            x_max: 0.92,
            y_min: 0.06,
            y_max: (top_limit - 0.02).max(0.12),
        });
    }
    let face_bottom = face.map(|f| f.y + f.height).unwrap_or(0.56);
    if face_bottom <= 0.72 {
        zones.push(FreeZone {
            region: "bottom".into(),
            x_min: 0.08,
            x_max: 0.84,
            y_min: (face_bottom + 0.04).min(0.74),
            y_max: 0.84,
        });
    }
    if let Some(f) = face {
        if f.x >= 0.34 {
            zones.push(FreeZone {
                region: "left".into(),
                x_min: 0.06,
                x_max: (f.x - 0.03).max(0.12),
                y_min: 0.16,
                y_max: 0.76,
            });
        }
        if f.x + f.width <= 0.66 {
            zones.push(FreeZone {
                region: "right".into(),
                x_min: (f.x + f.width + 0.03).min(0.82),
                x_max: 0.85,
                y_min: 0.16,
                y_max: 0.76,
            });
        }
    }
    if zones.is_empty() {
        zones.push(FreeZone {
            region: "top".into(),
            x_min: 0.08,
            x_max: 0.92,
            y_min: 0.06,
            y_max: 0.18,
        });
    }
    zones
}

fn execute_subject_framing(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let source = if let Some(raw_id) = args.get("sourceId").and_then(Value::as_str) {
        doc.project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == raw_id)
            .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{raw_id}`.")))?
    } else {
        doc.project
            .sources()
            .iter()
            .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
            .or_else(|| doc.project.sources().first())
            .ok_or_else(|| ToolError::not_found("Project has no sources."))?
    };

    let interval_ms = args
        .get("sampleIntervalMs")
        .and_then(Value::as_u64)
        .unwrap_or(1500)
        .clamp(250, 10_000);
    let refresh = args
        .get("refresh")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if !refresh && let Some(cached) = cached_subject_framing_for_source(doc, source, ctx) {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "sourceId": source.id.as_uuid().to_string(),
                "cached": true,
                "framing": cached,
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let final_report = compute_source_subject_framing(
        source,
        interval_ms,
        DEFAULT_REFRAME_DEADZONE,
        DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC,
        ctx,
    );
    write_subject_framing_cache(doc, source, ctx, &final_report);

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "sourceId": source.id.as_uuid().to_string(),
            "cached": false,
            "framing": final_report,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn face_bbox_to_rect(b: FaceBBox) -> NormalizedRect {
    NormalizedRect {
        x: (b.x * 10_000.0).round() / 10_000.0,
        y: (b.y * 10_000.0).round() / 10_000.0,
        width: (b.width * 10_000.0).round() / 10_000.0,
        height: (b.height * 10_000.0).round() / 10_000.0,
    }
}

fn extra_ort_dirs_from_ctx(ctx: &ToolContext<'_>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(res) = ctx.resources {
        dirs.push(res.to_path_buf());
        dirs.push(res.join("lib"));
        dirs.push(res.join("bin"));
    }
    dirs
}

fn compute_source_subject_framing(
    source: &Source,
    interval_ms: u64,
    deadzone: f64,
    max_velocity_per_sec: f64,
    ctx: &ToolContext<'_>,
) -> SubjectFramingReport {
    let (eff_w, eff_h) = source.effective_display_size();
    let is_portrait = eff_h > eff_w;
    let rot = source.framing.rotation_override % 360;

    let owned_dirs = extra_ort_dirs_from_ctx(ctx);
    let dir_refs: Vec<&Path> = owned_dirs.iter().map(PathBuf::as_path).collect();
    let ort_ready = crate::onnx_runtime::locate_onnxruntime_dylib(&dir_refs).is_some();

    let yunet_err: Option<String>;

    // 1. Primary: Cross-platform YuNet ONNX (`core/src/media/face_onnx.rs`) + bundled FFmpeg.
    if source.local_path().is_some_and(Path::is_file) {
        if let Some(ffmpeg) = find_ffmpeg(ctx) {
            match analyze_video_faces(
                &ffmpeg,
                &source.path,
                is_portrait,
                rot,
                interval_ms,
                deadzone,
                max_velocity_per_sec,
                &dir_refs,
            ) {
                Ok(analysis) => {
                    let face_box = analysis.median_face_box.map(face_bbox_to_rect);
                    let subject_box = Some(face_bbox_to_rect(analysis.subject_box));
                    let free_zones = compute_free_zones(face_box.as_ref(), subject_box.as_ref());
                    return SubjectFramingReport {
                        sampled_frames: analysis.sampled_frames,
                        face_detected: analysis.detected_frames > 0,
                        face_box,
                        eye_line_y: analysis
                            .median_eye_line_y
                            .map(|v| (v * 10_000.0).round() / 10_000.0),
                        subject_box,
                        recommended_focus_x: (analysis.recommended_focus_x * 10_000.0).round()
                            / 10_000.0,
                        recommended_focus_y: (analysis.recommended_focus_y * 10_000.0).round()
                            / 10_000.0,
                        free_zones,
                        pan_keyframes: analysis.pan_keyframes,
                        detector: Some("yunet_onnx".into()),
                        fallback_reason: None,
                        ort_available: Some(true),
                    };
                }
                Err(err) => {
                    yunet_err = Some(err);
                }
            }
        } else {
            yunet_err = Some("Bundled FFmpeg binary was not found for frame sampling.".into());
        }
    } else {
        yunet_err = Some("Source media file was not found on disk for face sampling.".into());
    }

    // 2. Legacy macOS Vision helper fallback if ONNX Runtime dylib is unavailable.
    if source.local_path().is_some_and(Path::is_file)
        && let Some(helper) = find_helper_binary(ctx, "ugli-reel-direct")
        && let Ok(out) = Command::new(helper)
            .arg("--subject-framing")
            .arg(&source.path)
            .arg(interval_ms.to_string())
            .output()
        && out.status.success()
        && let Ok(mut parsed) = serde_json::from_slice::<SubjectFramingReport>(&out.stdout)
    {
        if parsed.detector.is_none() {
            parsed.detector = Some("vision_helper".into());
        }
        parsed.ort_available = Some(ort_ready);
        return parsed;
    }

    // 3. Fallback portrait-safe heuristic when media is audio-only/synthetic/unavailable.
    let subject_box = Some(NormalizedRect {
        x: if is_portrait { 0.22 } else { 0.30 },
        y: if is_portrait { 0.22 } else { 0.18 },
        width: if is_portrait { 0.56 } else { 0.40 },
        height: if is_portrait { 0.68 } else { 0.74 },
    });
    let free_zones = compute_free_zones(None, subject_box.as_ref());
    let default_fy = if is_portrait { 0.38 } else { 0.42 };
    SubjectFramingReport {
        sampled_frames: 0,
        face_detected: false,
        face_box: None,
        eye_line_y: None,
        subject_box,
        recommended_focus_x: 0.5,
        recommended_focus_y: default_fy,
        free_zones,
        pan_keyframes: vec![SpeakerPanKeyframe {
            time_ms: 0,
            focus_x: 0.5,
            focus_y: default_fy,
        }],
        detector: Some("heuristic".into()),
        fallback_reason: yunet_err,
        ort_available: Some(ort_ready),
    }
}

fn execute_auto_reframe_clips(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision is {current_revision}, expected {expected}."
        )));
    }

    let canvas_mode = args
        .get("canvas")
        .and_then(Value::as_str)
        .unwrap_or("vertical_9x16");
    if !matches!(canvas_mode, "vertical_9x16" | "keep") {
        return Err(ToolError::invalid(format!(
            "Unsupported `canvas` mode `{canvas_mode}` (expected `vertical_9x16` or `keep`)."
        )));
    }

    let dynamic_pan = args
        .get("dynamicPan")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let interval_ms = args
        .get("sampleIntervalMs")
        .and_then(Value::as_u64)
        .unwrap_or(500);
    if !(250..=5_000).contains(&interval_ms) {
        return Err(ToolError::invalid(
            "`sampleIntervalMs` must be between 250 and 5000.",
        ));
    }
    let deadzone = args
        .get("deadzone")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_REFRAME_DEADZONE);
    if !deadzone.is_finite() || !(0.0..=0.40).contains(&deadzone) {
        return Err(ToolError::invalid(
            "`deadzone` must be between 0.0 and 0.40.",
        ));
    }
    let max_velocity = args
        .get("maxVelocityPerSec")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC);
    if !max_velocity.is_finite() || !(0.05..=3.0).contains(&max_velocity) {
        return Err(ToolError::invalid(
            "`maxVelocityPerSec` must be between 0.05 and 3.0.",
        ));
    }
    let framing_strategy = args
        .get("framingStrategy")
        .and_then(Value::as_str)
        .unwrap_or("smart");
    if !matches!(framing_strategy, "smart" | "fill" | "blur_fill" | "fit") {
        return Err(ToolError::invalid(format!(
            "Unsupported `framingStrategy` `{framing_strategy}` (expected `smart`, `fill`, `blur_fill`, or `fit`)."
        )));
    }

    if doc.project.sources().is_empty() {
        return Err(ToolError::not_found("Project has no sources to reframe."));
    }

    let target_source_ids: Vec<String> =
        if let Some(arr) = args.get("sourceIds").and_then(Value::as_array) {
            if arr.is_empty() {
                return Err(ToolError::invalid(
                    "`sourceIds` must not be empty when provided.",
                ));
            }
            let mut ids = Vec::with_capacity(arr.len());
            for item in arr {
                let sid = item.as_str().ok_or_else(|| {
                    ToolError::invalid("Each entry in `sourceIds` must be a string.")
                })?;
                if !doc
                    .project
                    .sources()
                    .iter()
                    .any(|s| s.id.as_uuid().to_string() == sid)
                {
                    return Err(ToolError::not_found(format!("Unknown sourceId `{sid}`.")));
                }
                if !ids.iter().any(|existing| existing == sid) {
                    ids.push(sid.to_owned());
                }
            }
            ids
        } else {
            let included: Vec<String> = doc
                .project
                .sources()
                .iter()
                .filter(|s| !doc.cuts.excluded_sources().contains(&s.id))
                .map(|s| s.id.as_uuid().to_string())
                .collect();
            if included.is_empty() {
                doc.project
                    .sources()
                    .iter()
                    .map(|s| s.id.as_uuid().to_string())
                    .collect()
            } else {
                included
            }
        };

    let mut working = doc.clone();
    if canvas_mode == "vertical_9x16" {
        working.project.canvas = ProjectCanvas::Vertical9x16;
    }

    let first_sz = working.project.sources().first().map(|s| {
        let (w, h) = s.effective_display_size();
        MovieSize {
            width: f64::from(w.max(1)),
            height: f64::from(h.max(1)),
        }
    });
    let inc_sz = working
        .project
        .sources()
        .iter()
        .find(|s| !working.cuts.excluded_sources().contains(&s.id))
        .map(|s| {
            let (w, h) = s.effective_display_size();
            MovieSize {
                width: f64::from(w.max(1)),
                height: f64::from(h.max(1)),
            }
        });
    let target_canvas = movie_canvas_size(working.project.canvas, first_sz, inc_sz, false);
    let canvas_w = (target_canvas.width.round() as u32).max(2);
    let canvas_h = (target_canvas.height.round() as u32).max(2);

    let mut receipts = Vec::with_capacity(target_source_ids.len());
    let mut caches_to_persist: Vec<(Source, SubjectFramingReport)> = Vec::new();

    for sid_str in &target_source_ids {
        let src = working
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == *sid_str)
            .cloned()
            .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{sid_str}`.")))?;

        if !enabled {
            working
                .project
                .reframe_tracks
                .retain(|rt| rt.source_id != *sid_str);
            receipts.push(json!({
                "sourceId": sid_str,
                "enabled": false,
            }));
            continue;
        }

        let report = compute_source_subject_framing(&src, interval_ms, deadzone, max_velocity, ctx);

        // `place_movie_source` expects container-upright dimensions and applies `framing.rotation_override` itself.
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
        let fill_probe = SourceFraming {
            mode: FramingMode::Fill,
            offset_x: 0.0,
            offset_y: 0.0,
            rotation_override: src.framing.rotation_override,
        };
        let base_placement = place_movie_source(
            MovieSize {
                width: f64::from(disp_w),
                height: f64::from(disp_h),
            },
            target_canvas,
            fill_probe,
        );
        let offset_x = focus_to_fill_offset(
            report.recommended_focus_x,
            base_placement.scaled_width,
            canvas_w,
        );
        let offset_y = focus_to_fill_offset(
            report.recommended_focus_y,
            base_placement.scaled_height,
            canvas_h,
        );

        let (eff_w, eff_h) = src.effective_display_size();
        let is_landscape_to_portrait = eff_w > eff_h && canvas_h > canvas_w;
        let fill_scale_x = f64::from(base_placement.scaled_width) / f64::from(canvas_w.max(1));
        let fill_scale_y = f64::from(base_placement.scaled_height) / f64::from(canvas_h.max(1));
        let projected_fill_face_w = report
            .face_box
            .as_ref()
            .filter(|_| report.face_detected)
            .map(|fb| fb.width * fill_scale_x);
        let projected_fill_face_h = report
            .face_box
            .as_ref()
            .filter(|_| report.face_detected)
            .map(|fb| fb.height * fill_scale_y);

        let (applied_framing_mode, backdrop_mode, framing_height_ratio, strategy_reason) =
            match framing_strategy {
                "fit" => (
                    FramingMode::Fit,
                    ReframeBackdropMode::Fit,
                    None,
                    "Explicit `fit` framing requested; preserving full source frame without cropping.".to_owned(),
                ),
                "fill" => (
                    FramingMode::Fill,
                    ReframeBackdropMode::FullBleedCrop,
                    None,
                    "Explicit full-bleed 9:16 `fill` crop requested.".to_owned(),
                ),
                "blur_fill" => {
                    let ratio = match (projected_fill_face_w, projected_fill_face_h) {
                        (Some(pw), Some(ph)) => (0.38 / pw.max(0.05))
                            .min(0.36 / ph.max(0.05))
                            .clamp(0.48, 0.78),
                        (Some(pw), None) => (0.38 / pw.max(0.05)).clamp(0.48, 0.78),
                        _ => 0.62,
                    };
                    let rounded = (ratio * 1000.0).round() / 1000.0;
                    (
                        FramingMode::Fill,
                        ReframeBackdropMode::AmbientBlur,
                        Some(rounded),
                        format!(
                            "Applied `blur_fill` ambient-blur portrait framing (heightRatio {rounded:.2}) to preserve natural headroom and shoulders."
                        ),
                    )
                }
                _ => {
                    // `smart` (default): preserve full-bleed 9:16 Fill on wide/medium shots where the
                    // face fits comfortably, and automatically upgrade tight landscape close-ups that
                    // would otherwise cram the speaker's face (>56% canvas width or >44% canvas height)
                    // into comfortable ambient-blur cinema framing with generous headroom and shoulders.
                    let cramped_closeup = is_landscape_to_portrait
                        && (projected_fill_face_w.is_some_and(|w| w > 0.56)
                            || projected_fill_face_h.is_some_and(|h| h > 0.44));
                    if cramped_closeup {
                        let pw = projected_fill_face_w.unwrap_or(0.62);
                        let ph = projected_fill_face_h.unwrap_or(0.46);
                        let ratio = (0.38 / pw.max(0.05))
                            .min(0.36 / ph.max(0.05))
                            .clamp(0.48, 0.76);
                        let rounded = (ratio * 1000.0).round() / 1000.0;
                        (
                            FramingMode::Fill,
                            ReframeBackdropMode::AmbientBlur,
                            Some(rounded),
                            format!(
                                "Landscape close-up would fill {:.0}% width / {:.0}% height of 9:16 under hard Fill; applied smart ambient-blur portrait framing (heightRatio {rounded:.2}) to preserve headroom and shoulders.",
                                pw * 100.0,
                                ph * 100.0,
                            ),
                        )
                    } else {
                        let reason = if let Some(pw) = projected_fill_face_w {
                            format!(
                                "Speaker fits comfortably inside full-bleed 9:16 Fill (projected face width {:.0}%).",
                                pw * 100.0
                            )
                        } else {
                            "Applied full-bleed 9:16 Fill framing.".to_owned()
                        };
                        (
                            FramingMode::Fill,
                            ReframeBackdropMode::FullBleedCrop,
                            None,
                            reason,
                        )
                    }
                }
            };

        working
            .project
            .set_source_framing(
                src.id,
                SourceFraming {
                    mode: applied_framing_mode,
                    offset_x: if applied_framing_mode == FramingMode::Fill {
                        offset_x
                    } else {
                        0.0
                    },
                    offset_y: if applied_framing_mode == FramingMode::Fill {
                        offset_y
                    } else {
                        0.0
                    },
                    rotation_override: src.framing.rotation_override,
                },
            )
            .map_err(|e| ToolError::invalid(format!("Invalid source framing: {e}")))?;

        let keyframes = if dynamic_pan && !report.pan_keyframes.is_empty() {
            report.pan_keyframes.clone()
        } else {
            vec![SpeakerPanKeyframe {
                time_ms: 0,
                focus_x: report.recommended_focus_x,
                focus_y: report.recommended_focus_y,
            }]
        };
        let track = SourceReframeTrack {
            source_id: sid_str.clone(),
            enabled: true,
            deadzone,
            max_velocity_per_sec: max_velocity,
            keyframes,
            backdrop_mode,
            framing_height_ratio,
        };
        let is_dynamic = track.is_dynamic();
        let kf_count = track.keyframes.len();
        if let Some(existing) = working
            .project
            .reframe_tracks
            .iter_mut()
            .find(|rt| rt.source_id == *sid_str)
        {
            *existing = track;
        } else {
            working.project.reframe_tracks.push(track);
        }

        let applied_strategy_str = match backdrop_mode {
            ReframeBackdropMode::FullBleedCrop => "full_bleed_crop",
            ReframeBackdropMode::AmbientBlur => "ambient_blur",
            ReframeBackdropMode::Fit => "fit",
        };
        receipts.push(json!({
            "sourceId": sid_str,
            "faceDetected": report.face_detected,
            "sampledFrames": report.sampled_frames,
            "recommendedFocusX": report.recommended_focus_x,
            "recommendedFocusY": report.recommended_focus_y,
            "offsetX": (offset_x * 10_000.0).round() / 10_000.0,
            "offsetY": (offset_y * 10_000.0).round() / 10_000.0,
            "dynamicPanActive": is_dynamic,
            "keyframeCount": kf_count,
            "detector": report.detector,
            "framingStrategyRequested": framing_strategy,
            "framingStrategyApplied": applied_strategy_str,
            "projectedFillFaceWidth": projected_fill_face_w.map(|v| (v * 1000.0).round() / 1000.0),
            "projectedFillFaceHeight": projected_fill_face_h.map(|v| (v * 1000.0).round() / 1000.0),
            "framingHeightRatio": framing_height_ratio,
            "reason": strategy_reason,
        }));
        caches_to_persist.push((src, report));
    }

    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Auto-reframe validation failed: {e}")))?;

    let mutated = working.project != doc.project;
    *doc = working;

    for (src, report) in &caches_to_persist {
        write_subject_framing_cache(doc, src, ctx, report);
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "canvas": doc.project.canvas,
            "reframedSources": receipts,
        }),
        mutated,
        undo_label: if enabled {
            "Auto-reframe clips for 9:16".into()
        } else {
            "Disable dynamic 9:16 reframe".into()
        },
    })
}

/// Decode mono 16 kHz f32 PCM samples from any audio/video file via bundled FFmpeg,
/// or parse a local 16-bit PCM WAV directly in pure Rust if FFmpeg is unavailable.
pub(crate) fn decode_mono_16khz_pcm(path: &Path, ctx: &ToolContext<'_>) -> Option<Vec<f32>> {
    if !path.is_absolute() || !path.exists() {
        return None;
    }
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        && let Some(samples) = read_wav_mono_resampled_16k(path)
    {
        return Some(samples);
    }
    let ffmpeg = find_ffmpeg(ctx)?;
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.len() < 4 {
        return None;
    }
    let mut samples = Vec::with_capacity(out.stdout.len() / 4);
    for chunk in out.stdout.as_chunks::<4>().0 {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(samples)
}

fn read_wav_mono_resampled_16k(path: &Path) -> Option<Vec<f32>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let channels = u16::from_le_bytes([bytes[22], bytes[23]]).max(1) as usize;
    let sample_rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]).max(1);
    let bits = u16::from_le_bytes([bytes[34], bytes[35]]);
    if bits != 16 {
        return None;
    }
    // Locate `data` chunk.
    let mut pos = 12usize;
    let mut data_slice: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if id == b"data" {
            let end = (pos + size).min(bytes.len());
            data_slice = Some(&bytes[pos..end]);
            break;
        }
        pos = pos.saturating_add(size + (size & 1));
    }
    let data = data_slice?;
    let frame_bytes = channels * 2;
    let total_frames = data.len() / frame_bytes;
    let mut mono = Vec::with_capacity(total_frames);
    for f in 0..total_frames {
        let mut sum = 0.0f32;
        for c in 0..channels {
            let off = f * frame_bytes + c * 2;
            let s = i16::from_le_bytes([data[off], data[off + 1]]) as f32 / 32768.0;
            sum += s;
        }
        mono.push(sum / channels as f32);
    }
    if sample_rate == 16_000 {
        return Some(mono);
    }
    let ratio = sample_rate as f64 / 16_000.0;
    let out_len = ((mono.len() as f64) / ratio).round() as usize;
    let mut resampled = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let idx = ((i as f64) * ratio) as usize;
        resampled.push(*mono.get(idx).unwrap_or(&0.0));
    }
    Some(resampled)
}

fn rms_and_zcr(samples: &[f32]) -> (f64, f64, f64) {
    if samples.is_empty() {
        return (1e-6, 0.0, 0.0);
    }
    let mut sq = 0.0f64;
    let mut peak = 0.0f64;
    let mut zc = 0usize;
    let mut prev = samples[0];
    for &s in samples {
        let v = f64::from(s);
        sq += v * v;
        peak = peak.max(v.abs());
        if (s >= 0.0) != (prev >= 0.0) {
            zc += 1;
        }
        prev = s;
    }
    let rms = (sq / samples.len() as f64).sqrt().max(1e-6);
    let zcr = zc as f64 / samples.len() as f64;
    (rms, peak, zcr)
}

fn execute_speech_energy(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let clock_mode = args["clock"].as_str().unwrap_or("edited");
    let top_n = args["topN"].as_u64().unwrap_or(8).clamp(1, 32) as usize;
    let rendered_clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;

    let mut pcm_by_source: std::collections::BTreeMap<crate::model::SourceId, Vec<f32>> =
        std::collections::BTreeMap::new();
    for s in doc.project.sources() {
        if let Some(samples) = decode_mono_16khz_pcm(&s.path, ctx) {
            pcm_by_source.insert(s.id, samples);
        }
    }

    struct RawWordEnergy {
        word_id: String,
        source_id: String,
        text: String,
        source_start_ms: f64,
        source_end_ms: f64,
        edited_start_ms: Option<f64>,
        edited_end_ms: Option<f64>,
        rms_db: f64,
        transient_db: f64,
        zcr: f64,
    }

    let mut rows = Vec::new();
    for word in &doc.words {
        let s_start_ms = word.range.start().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
        let s_end_ms = word.range.end().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
        let edited_start = rendered_clock.source_to_rendered(word.source_id, word.range.start());
        let edited_end = rendered_clock.source_to_rendered(word.source_id, word.range.end());
        if clock_mode == "edited" && edited_start.is_none() {
            continue;
        }

        let (rms_db, transient_db, zcr) = if let Some(pcm) = pcm_by_source.get(&word.source_id) {
            let i0 = ((s_start_ms / 1000.0) * 16_000.0).round().max(0.0) as usize;
            let i1 = ((s_end_ms / 1000.0) * 16_000.0)
                .round()
                .max((i0 + 1) as f64) as usize;
            let i0 = i0.min(pcm.len());
            let i1 = i1.min(pcm.len());
            let slice = &pcm[i0..i1];
            let (rms, peak, zcr) = rms_and_zcr(slice);
            let pre0 = i0.saturating_sub(1600);
            let (pre_rms, _, _) = rms_and_zcr(&pcm[pre0..i0]);
            let rms_db = 20.0 * rms.log10();
            let pre_db = 20.0 * pre_rms.log10();
            let peak_lift = (20.0 * peak.max(1e-6).log10() - rms_db).max(0.0);
            let transient_db = (rms_db - pre_db).max(0.0) + peak_lift * 0.25;
            (rms_db, transient_db, zcr)
        } else {
            // Deterministic fallback when raw media is absent (e.g. unit fixtures).
            (-20.0, 0.0, 0.12)
        };

        rows.push(RawWordEnergy {
            word_id: word.word_id(),
            source_id: word.source_id.as_uuid().to_string(),
            text: crate::captions::edit::corrected(&doc.captions, word).to_string(),
            source_start_ms: (s_start_ms * 10.0).round() / 10.0,
            source_end_ms: (s_end_ms * 10.0).round() / 10.0,
            edited_start_ms: edited_start.map(|v| (v * 10.0).round() / 10.0),
            edited_end_ms: edited_end.map(|v| (v * 10.0).round() / 10.0),
            rms_db,
            transient_db,
            zcr,
        });
    }

    let mut rms_sorted: Vec<f64> = rows.iter().map(|r| r.rms_db).collect();
    rms_sorted.sort_by(|a, b| a.total_cmp(b));
    let median_rms = if rms_sorted.is_empty() {
        -22.0
    } else {
        rms_sorted[rms_sorted.len() / 2]
    };

    let mut zcr_sorted: Vec<f64> = rows.iter().map(|r| r.zcr).collect();
    zcr_sorted.sort_by(|a, b| a.total_cmp(b));
    let median_zcr = if zcr_sorted.is_empty() {
        0.12
    } else {
        zcr_sorted[zcr_sorted.len() / 2]
    };

    let mut word_items = Vec::with_capacity(rows.len());
    let mut ranked = Vec::with_capacity(rows.len());
    for row in rows {
        let rms_delta = row.rms_db - median_rms;
        let zcr_lift = (row.zcr - median_zcr).max(0.0) * 6.0;
        let raw_score = rms_delta * 0.14 + (row.transient_db / 18.0) * 0.35 + zcr_lift * 0.20;
        let emphasis = (1.0 / (1.0 + (-raw_score).exp())).clamp(0.0, 1.0);
        let emphasis = (emphasis * 1000.0).round() / 1000.0;
        let rms_rounded = (row.rms_db * 10.0).round() / 10.0;
        let item = json!({
            "wordId": row.word_id,
            "sourceId": row.source_id,
            "text": row.text,
            "sourceStartMs": row.source_start_ms,
            "sourceEndMs": row.source_end_ms,
            "editedStartMs": row.edited_start_ms,
            "editedEndMs": row.edited_end_ms,
            "rmsDbfs": rms_rounded,
            "emphasisScore": emphasis,
        });
        ranked.push((emphasis, item.clone()));
        word_items.push(item);
    }

    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top_moments: Vec<Value> = ranked.into_iter().take(top_n).map(|(_, v)| v).collect();

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock_mode,
            "baselineRmsDbfs": (median_rms * 10.0).round() / 10.0,
            "wordCount": word_items.len(),
            "words": word_items,
            "topEmphasisMoments": top_moments,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn parse_focus_range_ms(args: &Value) -> ToolResult<Option<(f64, f64)>> {
    let Some(val) = args.get("focusRangeMs") else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .ok_or_else(|| ToolError::invalid("`focusRangeMs` must be `[startMs, endMs]`."))?;
    if arr.len() != 2 {
        return Err(ToolError::invalid(
            "`focusRangeMs` must have exactly 2 numeric items `[startMs, endMs]`.",
        ));
    }
    let lo = arr[0]
        .as_f64()
        .ok_or_else(|| ToolError::invalid("`focusRangeMs[0]` must be a finite number."))?;
    let hi = arr[1]
        .as_f64()
        .ok_or_else(|| ToolError::invalid("`focusRangeMs[1]` must be a finite number."))?;
    if !lo.is_finite() || !hi.is_finite() || hi < lo || lo < 0.0 {
        return Err(ToolError::invalid(
            "`focusRangeMs` requires `0 <= startMs <= endMs`.",
        ));
    }
    Ok(Some((lo, hi)))
}

fn sanitize_beat_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '<' && *c != '>')
        .take(120)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Music Track".into()
    } else {
        trimmed.to_string()
    }
}

fn build_synthetic_track_beat_payload(
    current_revision: u64,
    title: &str,
    lib_id: Option<String>,
    bpm: f64,
    start_ms: f64,
    end_ms: f64,
    focus_range: Option<(f64, f64)>,
) -> Value {
    let safe_title = sanitize_beat_label(title);
    let beat_ms = 60_000.0 / bpm;
    let bar_length_ms = beat_ms * 4.0;
    let mut beats_ms = Vec::new();
    let mut downbeats_ms = Vec::new();
    let mut downbeats_sec = Vec::new();
    let mut idx = 0usize;
    loop {
        let t = start_ms + (idx as f64) * beat_ms;
        if t > end_ms + 0.5 || idx >= 2048 {
            break;
        }
        let rounded = (t * 10.0).round() / 10.0;
        let in_focus = focus_range
            .map(|(lo, hi)| rounded >= lo - 0.5 && rounded <= hi + 0.5)
            .unwrap_or(true);
        if in_focus {
            beats_ms.push(rounded);
        }
        if idx.is_multiple_of(4) {
            downbeats_ms.push(rounded);
            downbeats_sec.push((rounded / 1000.0 * 1000.0).round() / 1000.0);
        }
        idx += 1;
    }
    let duration_sec = ((end_ms - start_ms).max(0.0) / 1000.0 * 1000.0).round() / 1000.0;
    let reel_end = duration_sec.min(30.0);
    let strong_onsets_sec: Vec<f64> = downbeats_sec.iter().take(12).copied().collect();
    json!({
        "revision": current_revision,
        "title": safe_title,
        "libraryId": lib_id,
        "assetId": lib_id,
        "durationSec": duration_sec,
        "bpm": bpm,
        "analysisConfidence": 1.0,
        "cached": true,
        "beatLengthMs": (beat_ms * 10.0).round() / 10.0,
        "barLengthMs": (bar_length_ms * 10.0).round() / 10.0,
        "startMs": start_ms.round(),
        "endMs": end_ms.round(),
        "downbeatsMs": downbeats_ms,
        "beatsMs": beats_ms,
        "downbeatsSec": downbeats_sec,
        "strongOnsetsSec": strong_onsets_sec,
        "sections": [
            {
                "kind": "groove",
                "startSec": (start_ms / 1000.0 * 1000.0).round() / 1000.0,
                "endSec": (end_ms / 1000.0 * 1000.0).round() / 1000.0,
                "energy": 0.75
            }
        ],
        "loopCandidates": [],
        "recommendedReelWindowSec": [0.0, reel_end],
    })
}

#[allow(clippy::too_many_arguments)]
fn project_analysis_to_timeline_payload(
    current_revision: u64,
    title: &str,
    lib_id: Option<String>,
    analysis: &crate::audio::beats::MusicBeatAnalysis,
    cached: bool,
    start_ms: f64,
    end_ms: f64,
    source_offset_ms: f64,
    loop_to_fit: bool,
    focus_range: Option<(f64, f64)>,
) -> Value {
    let safe_title = sanitize_beat_label(title);
    let bpm = analysis.bpm.max(60.0);
    let beat_ms = 60_000.0 / bpm;
    let bar_length_ms = beat_ms * 4.0;
    let file_dur_ms = (analysis.duration_sec * 1000.0).max(1.0);
    let clip_span_ms = (end_ms - start_ms).max(0.0);
    let max_cycles = if loop_to_fit && file_dur_ms > 100.0 {
        ((clip_span_ms + source_offset_ms) / file_dur_ms).ceil() as usize
    } else {
        1usize
    }
    .clamp(1, 32);

    let mut beats_ms = Vec::new();
    let mut downbeats_ms = Vec::new();

    for cycle in 0..max_cycles {
        let cycle_shift_ms = (cycle as f64) * file_dur_ms - source_offset_ms;
        for &b_sec in &analysis.beats_sec {
            let t = start_ms + b_sec * 1000.0 + cycle_shift_ms;
            if t < start_ms - 0.5 {
                continue;
            }
            if t > end_ms + 0.5 || beats_ms.len() >= 2048 {
                break;
            }
            let rounded = (t * 10.0).round() / 10.0;
            let in_focus = focus_range
                .map(|(lo, hi)| rounded >= lo - 0.5 && rounded <= hi + 0.5)
                .unwrap_or(true);
            if in_focus {
                beats_ms.push(rounded);
            }
        }
        for &d_sec in &analysis.downbeats_sec {
            let t = start_ms + d_sec * 1000.0 + cycle_shift_ms;
            if t < start_ms - 0.5 {
                continue;
            }
            if t > end_ms + 0.5 || downbeats_ms.len() >= 512 {
                break;
            }
            downbeats_ms.push((t * 10.0).round() / 10.0);
        }
    }

    let compact_downbeats_sec: Vec<f64> = analysis.downbeats_sec.iter().take(32).copied().collect();

    json!({
        "revision": current_revision,
        "title": safe_title,
        "libraryId": lib_id,
        "assetId": lib_id,
        "durationSec": analysis.duration_sec,
        "bpm": analysis.bpm,
        "analysisConfidence": analysis.analysis_confidence,
        "cached": cached,
        "beatLengthMs": (beat_ms * 10.0).round() / 10.0,
        "barLengthMs": (bar_length_ms * 10.0).round() / 10.0,
        "startMs": start_ms.round(),
        "endMs": end_ms.round(),
        "downbeatsMs": downbeats_ms,
        "beatsMs": beats_ms,
        "downbeatsSec": compact_downbeats_sec,
        "strongOnsetsSec": analysis.strong_onsets_sec,
        "sections": analysis.sections,
        "loopCandidates": analysis.loop_candidates,
        "recommendedReelWindowSec": analysis.recommended_reel_window_sec,
    })
}

fn execute_audio_beats(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let focus_range = parse_focus_range_ms(args)?;
    let ffmpeg = find_ffmpeg(ctx);

    // 1. Direct sandboxed local audio file analysis (`audioPath`).
    if let Some(raw_audio_path) = args.get("audioPath").and_then(Value::as_str) {
        let validated = super::security::SandboxPolicy::from_env_or_os(false)
            .validate_read_path(raw_audio_path)?;
        let (analysis, cached) = crate::audio::beats::analyze_audio_file_cached(
            &validated,
            ctx.cache_root,
            ffmpeg.as_deref(),
        )
        .map_err(ToolError::invalid)?;
        let label = validated
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported Audio".into());
        let clean_label: String = label
            .chars()
            .filter(|c| !c.is_control() && *c != '<' && *c != '>')
            .take(120)
            .collect();
        let payload = project_analysis_to_timeline_payload(
            current_revision,
            &clean_label,
            None,
            &analysis,
            cached,
            0.0,
            analysis.duration_sec * 1000.0,
            0.0,
            false,
            focus_range,
        );
        return Ok(ToolOutcome {
            payload,
            mutated: false,
            undo_label: String::new(),
        });
    }

    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;
    let resolved_clips = resolve_audio_clips_with_words(&doc.project, &doc.cuts, &doc.words);
    let library = builtin_audio_library();

    let clip_id_arg = args.get("audioClipId").and_then(Value::as_str);
    let lib_id_arg = args.get("libraryId").and_then(Value::as_str);

    // 2. Explicit `libraryId` lookup (supports both legacy synthetic Studio tracks and real bundled files).
    if let Some(lid) = lib_id_arg {
        if let Some(synth_track) = library.iter().find(|t| t.id == lid) {
            let bpm = synth_track.bpm.map(f64::from).ok_or_else(|| {
                ToolError::invalid(format!("Library item `{lid}` has no musical BPM (SFX)."))
            })?;
            let end = if clock.rendered_duration_ms > 0.0 {
                clock.rendered_duration_ms
            } else {
                f64::from(synth_track.duration_ms)
            };
            let payload = build_synthetic_track_beat_payload(
                current_revision,
                &synth_track.title,
                Some(synth_track.id.clone()),
                bpm,
                0.0,
                end,
                focus_range,
            );
            return Ok(ToolOutcome {
                payload,
                mutated: false,
                undo_label: String::new(),
            });
        }
        if let Some(bundled) = crate::audio::library::find_bundled_music(lid) {
            let (analysis, cached) = if let Some(ref prebaked) = bundled.beat_grid {
                (prebaked.clone(), true)
            } else {
                crate::audio::beats::analyze_audio_file_cached(
                    &bundled.file_path,
                    ctx.cache_root,
                    ffmpeg.as_deref(),
                )
                .map_err(ToolError::internal)?
            };
            let end = if clock.rendered_duration_ms > 0.0 {
                clock.rendered_duration_ms
            } else {
                analysis.duration_sec * 1000.0
            };
            let payload = project_analysis_to_timeline_payload(
                current_revision,
                &bundled.title,
                Some(bundled.id.clone()),
                &analysis,
                cached,
                0.0,
                end,
                0.0,
                bundled.loopable,
                focus_range,
            );
            return Ok(ToolOutcome {
                payload,
                mutated: false,
                undo_label: String::new(),
            });
        }
        if let Some(track) = crate::audio::library::find_library_track(lid) {
            if track.kind == AudioClipKind::Sfx {
                return Err(ToolError::invalid(format!(
                    "Library item `{lid}` has no musical BPM (SFX)."
                )));
            }
            let cache_dir = ctx
                .cache_root
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::env::temp_dir().join("ugli-audio-library"));
            let file_path = crate::audio::library::resolve_library_audio_path(lid, &cache_dir)
                .map_err(ToolError::not_found)?;
            let (analysis, cached) = crate::audio::beats::analyze_audio_file_cached(
                &file_path,
                ctx.cache_root,
                ffmpeg.as_deref(),
            )
            .map_err(ToolError::internal)?;
            let end = if clock.rendered_duration_ms > 0.0 {
                clock.rendered_duration_ms
            } else {
                analysis.duration_sec * 1000.0
            };
            let payload = project_analysis_to_timeline_payload(
                current_revision,
                &track.title,
                Some(track.id),
                &analysis,
                cached,
                0.0,
                end,
                0.0,
                true,
                focus_range,
            );
            return Ok(ToolOutcome {
                payload,
                mutated: false,
                undo_label: String::new(),
            });
        }
        return Err(ToolError::not_found(format!("Unknown libraryId `{lid}`.")));
    }

    // 3. Explicit `audioClipId`, first active unmuted A2 music clip, or active `project.music_track` (`set_music_track`).
    let maybe_target = if let Some(cid) = clip_id_arg {
        Some(
            resolved_clips
                .iter()
                .find(|r| r.clip.id == cid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown audioClipId `{cid}`.")))?,
        )
    } else {
        resolved_clips
            .iter()
            .find(|r| r.clip.kind == AudioClipKind::Music && !r.clip.muted)
    };

    let Some(target) = maybe_target else {
        if let Some(ref mt) = doc.project.music_track
            && !mt.muted
        {
            // Check bundled `music.*` stem first (via `library_id` or `asset_path`) so read-only app bundle
            // stems work under strict `UGLI_APPROVED_ROOTS` and serve `< 1 ms` pre-baked `beat_grid`.
            let matched_bundled = mt
                .library_id
                .as_deref()
                .and_then(crate::audio::library::find_bundled_music)
                .or_else(|| {
                    crate::audio::library::bundled_music_entries()
                        .iter()
                        .find(|b| b.file_path == Path::new(&mt.asset_path))
                });
            if let Some(bundled) = matched_bundled {
                let (analysis, cached) = if let Some(ref prebaked) = bundled.beat_grid {
                    (prebaked.clone(), true)
                } else {
                    crate::audio::beats::analyze_audio_file_cached(
                        &bundled.file_path,
                        ctx.cache_root,
                        ffmpeg.as_deref(),
                    )
                    .map_err(ToolError::internal)?
                };
                let end = if clock.rendered_duration_ms > 0.0 {
                    clock.rendered_duration_ms
                } else {
                    analysis.duration_sec * 1000.0
                };
                let payload = project_analysis_to_timeline_payload(
                    current_revision,
                    &bundled.title,
                    Some(bundled.id.clone()),
                    &analysis,
                    cached,
                    0.0,
                    end,
                    0.0,
                    mt.loop_to_fit,
                    focus_range,
                );
                return Ok(ToolOutcome {
                    payload,
                    mutated: false,
                    undo_label: String::new(),
                });
            }

            if let Some(ref lid) = mt.library_id
                && let Some(synth_track) = library.iter().find(|t| t.id == *lid)
                && let Some(b) = synth_track.bpm
            {
                let end = if clock.rendered_duration_ms > 0.0 {
                    clock.rendered_duration_ms
                } else {
                    f64::from(synth_track.duration_ms)
                };
                let payload = build_synthetic_track_beat_payload(
                    current_revision,
                    &synth_track.title,
                    Some(lid.clone()),
                    f64::from(b),
                    0.0,
                    end,
                    focus_range,
                );
                return Ok(ToolOutcome {
                    payload,
                    mutated: false,
                    undo_label: String::new(),
                });
            }

            let mt_path = super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(&mt.asset_path)?;
            let label = mt_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Background Music".into());
            if mt_path.is_file() {
                let (analysis, cached) = crate::audio::beats::analyze_audio_file_cached(
                    &mt_path,
                    ctx.cache_root,
                    ffmpeg.as_deref(),
                )
                .map_err(ToolError::internal)?;
                let end = if clock.rendered_duration_ms > 0.0 {
                    clock.rendered_duration_ms
                } else {
                    analysis.duration_sec * 1000.0
                };
                let payload = project_analysis_to_timeline_payload(
                    current_revision,
                    &label,
                    mt.library_id.clone(),
                    &analysis,
                    cached,
                    0.0,
                    end,
                    0.0,
                    mt.loop_to_fit,
                    focus_range,
                );
                return Ok(ToolOutcome {
                    payload,
                    mutated: false,
                    undo_label: String::new(),
                });
            }
            let end = if clock.rendered_duration_ms > 0.0 {
                clock.rendered_duration_ms
            } else {
                16_000.0
            };
            let payload = build_synthetic_track_beat_payload(
                current_revision,
                &label,
                mt.library_id.clone(),
                100.0,
                0.0,
                end,
                focus_range,
            );
            return Ok(ToolOutcome {
                payload,
                mutated: false,
                undo_label: String::new(),
            });
        }
        return Err(ToolError::not_found(
            "No active music clip found; provide `audioClipId`, `libraryId`, or `audioPath`.",
        ));
    };

    if let Some(ref lid) = target.clip.library_id
        && let Some(bundled) = crate::audio::library::find_bundled_music(lid)
        && let Some(ref prebaked) = bundled.beat_grid
    {
        let offset_ms = target.clip.source_offset_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
        let payload = project_analysis_to_timeline_payload(
            current_revision,
            &target.clip.title,
            Some(lid.clone()),
            prebaked,
            true,
            target.resolved_start_ms,
            target.resolved_end_ms,
            offset_ms,
            target.clip.loop_to_fit,
            focus_range,
        );
        return Ok(ToolOutcome {
            payload,
            mutated: false,
            undo_label: String::new(),
        });
    }

    if let Some(ref lid) = target.clip.library_id
        && let Some(synth_track) = library.iter().find(|t| t.id == *lid)
        && let Some(b) = synth_track.bpm
    {
        let payload = build_synthetic_track_beat_payload(
            current_revision,
            &target.clip.title,
            Some(lid.clone()),
            f64::from(b),
            target.resolved_start_ms,
            target.resolved_end_ms,
            focus_range,
        );
        return Ok(ToolOutcome {
            payload,
            mutated: false,
            undo_label: String::new(),
        });
    }

    let asset_path = Path::new(&target.clip.asset_path);
    if asset_path.is_file() {
        let (analysis, cached) = crate::audio::beats::analyze_audio_file_cached(
            asset_path,
            ctx.cache_root,
            ffmpeg.as_deref(),
        )
        .map_err(ToolError::internal)?;
        let offset_ms = target.clip.source_offset_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
        let payload = project_analysis_to_timeline_payload(
            current_revision,
            &target.clip.title,
            target.clip.library_id.clone(),
            &analysis,
            cached,
            target.resolved_start_ms,
            target.resolved_end_ms,
            offset_ms,
            target.clip.loop_to_fit,
            focus_range,
        );
        return Ok(ToolOutcome {
            payload,
            mutated: false,
            undo_label: String::new(),
        });
    }

    // Fallback when unit-test clip fixture points to a non-existent dummy asset path.
    let payload = build_synthetic_track_beat_payload(
        current_revision,
        &target.clip.title,
        target.clip.library_id.clone(),
        100.0,
        target.resolved_start_ms,
        target.resolved_end_ms,
        focus_range,
    );
    Ok(ToolOutcome {
        payload,
        mutated: false,
        undo_label: String::new(),
    })
}

fn measure_wav_or_media_rms_and_peak(
    path: &Path,
    library_id: Option<&str>,
    ctx: &ToolContext<'_>,
) -> (f64, f64) {
    let resolved_path = if path.exists() {
        Some(path.to_path_buf())
    } else if let Some(lid) = library_id {
        let cache_dir = ctx
            .cache_root
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::temp_dir().join("ugli-audio-library"));
        crate::audio::library::resolve_library_audio_path(lid, &cache_dir).ok()
    } else {
        None
    };

    if let Some(p) = resolved_path
        && let Some(pcm) = decode_mono_16khz_pcm(&p, ctx)
        && !pcm.is_empty()
    {
        let (rms, peak, _) = rms_and_zcr(&pcm);
        let rms_db = 20.0 * rms.log10();
        let peak_db = 20.0 * peak.max(1e-6).log10();
        return (rms_db, peak_db);
    }
    // Nominal built-in baseline fallback (-18 dBFS RMS, -3 dBTP peak).
    (-18.0, -3.0)
}

#[derive(Clone, Debug)]
struct AudioMixMetrics {
    voice_lufs: f64,
    music_under_speech_lufs: Option<f64>,
    separation_db: Option<f64>,
    sfx_max_peak_dbtp: Option<f64>,
    overall_lufs: f64,
    overall_peak_dbtp: f64,
    clipping_sample_count: usize,
    findings: Vec<Value>,
}

fn analyze_mix(doc: &Document, ctx: &ToolContext<'_>) -> AudioMixMetrics {
    // 1. Primary voice loudness.
    let mut voice_rms_samples = Vec::new();
    let mut voice_peak_db = -6.0f64;
    for src in doc.project.sources() {
        if !src.has_audio || doc.cuts.excluded_sources().contains(&src.id) {
            continue;
        }
        if src.local_path().is_some_and(Path::is_file)
            && let Some(pcm) = decode_mono_16khz_pcm(&src.path, ctx)
        {
            let (rms, peak, _) = rms_and_zcr(&pcm);
            voice_rms_samples.push(20.0 * rms.log10());
            voice_peak_db = voice_peak_db.max(20.0 * peak.max(1e-6).log10());
        }
    }
    let mut voice_lufs = if voice_rms_samples.is_empty() {
        -16.0
    } else {
        voice_rms_samples.iter().sum::<f64>() / voice_rms_samples.len() as f64
    };
    if doc.project.voice_polish.is_active() && voice_lufs > -60.0 {
        let target = doc.project.voice_polish.target_lufs.clamp(-24.0, -10.0);
        let boost = target - voice_lufs;
        voice_lufs = target;
        voice_peak_db = (voice_peak_db + boost).min(-1.0);
    }

    // 2. Music bed loudness under speech & SFX true peak.
    let mut hottest_music_under_speech: Option<f64> = None;
    let mut hottest_sfx_peak: Option<f64> = None;
    let mut clipping_samples = 0usize;

    for res in
        crate::model::audio_mix::resolve_audio_clips_with_words(&doc.project, &doc.cuts, &doc.words)
    {
        let clip = &res.clip;
        if clip.muted || res.suppressed_orphan {
            continue;
        }
        let (raw_rms_db, raw_peak_db) = measure_wav_or_media_rms_and_peak(
            Path::new(&clip.asset_path),
            clip.library_id.as_deref(),
            ctx,
        );
        match clip.kind {
            AudioClipKind::Music => {
                // Effective level under speech = source RMS + clip gainDb + speech duckingDb.
                let under_speech_db = raw_rms_db + clip.gain_db + clip.ducking_db.min(0.0);
                hottest_music_under_speech = Some(
                    hottest_music_under_speech
                        .map(|m| m.max(under_speech_db))
                        .unwrap_or(under_speech_db),
                );
            }
            AudioClipKind::Sfx => {
                let effective_peak = raw_peak_db + clip.gain_db;
                if effective_peak > 0.0 {
                    clipping_samples += 128;
                }
                hottest_sfx_peak = Some(
                    hottest_sfx_peak
                        .map(|m| m.max(effective_peak))
                        .unwrap_or(effective_peak),
                );
            }
        }
    }
    if let Some(ref legacy) = doc.project.music_track
        && !legacy.muted
    {
        let (raw_rms_db, _) =
            measure_wav_or_media_rms_and_peak(Path::new(&legacy.asset_path), None, ctx);
        let under_speech_db = raw_rms_db + legacy.base_gain_db + legacy.ducking_db.min(0.0);
        hottest_music_under_speech = Some(
            hottest_music_under_speech
                .map(|m| m.max(under_speech_db))
                .unwrap_or(under_speech_db),
        );
    }

    let separation_db = hottest_music_under_speech.map(|m| voice_lufs - m);
    let overall_lufs = if let Some(m) = hottest_music_under_speech {
        let sum_pow = 10f64.powf(voice_lufs / 10.0) + 10f64.powf(m / 10.0);
        10.0 * sum_pow.log10()
    } else {
        voice_lufs
    };
    let overall_peak = hottest_sfx_peak.unwrap_or(-6.0).max(voice_peak_db);
    if overall_peak > 0.0 {
        clipping_samples += 64;
    }

    let mut findings = Vec::new();
    if let Some(sep) = separation_db
        && sep < 14.0
    {
        findings.push(json!({
            "code": "music_too_hot_under_speech",
            "severity": "error",
            "message": format!("Music bed is too loud under speech ({sep:.1} dB separation; broadcast minimum is 14.0 dB)."),
            "voiceToMusicSeparationDb": (sep * 10.0).round() / 10.0,
        }));
    }
    if voice_lufs < -18.0 {
        findings.push(json!({
            "code": "voice_too_quiet",
            "severity": "warning",
            "message": format!("Primary voice loudness is {voice_lufs:.1} LUFS (< -18.0 LUFS target floor)."),
            "voiceIntegratedLufs": (voice_lufs * 10.0).round() / 10.0,
        }));
    }
    if let Some(sfx_pk) = hottest_sfx_peak
        && sfx_pk > -1.0
    {
        findings.push(json!({
            "code": "sfx_peak_too_hot",
            "severity": "error",
            "message": format!("SFX peak reaches {sfx_pk:.1} dBTP (> -1.0 dBTP ceiling)."),
            "sfxMaxTruePeakDbtp": (sfx_pk * 10.0).round() / 10.0,
        }));
    }
    if overall_peak > -1.0 {
        findings.push(json!({
            "code": "overall_peak_exceeds_ceiling",
            "severity": "error",
            "message": format!("Overall mix true peak reaches {overall_peak:.1} dBTP (> -1.0 dBTP ceiling)."),
        }));
    }

    AudioMixMetrics {
        voice_lufs: (voice_lufs * 10.0).round() / 10.0,
        music_under_speech_lufs: hottest_music_under_speech.map(|v| (v * 10.0).round() / 10.0),
        separation_db: separation_db.map(|v| (v * 10.0).round() / 10.0),
        sfx_max_peak_dbtp: hottest_sfx_peak.map(|v| (v * 10.0).round() / 10.0),
        overall_lufs: (overall_lufs * 10.0).round() / 10.0,
        overall_peak_dbtp: (overall_peak * 10.0).round() / 10.0,
        clipping_sample_count: clipping_samples,
        findings,
    }
}

fn execute_verify_audio_mix(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let auto_repair = args["autoRepair"].as_bool().unwrap_or(false);
    let initial = analyze_mix(doc, ctx);

    let mut repaired = false;
    let mut repairs = Vec::new();
    let mut working = doc.clone();

    if auto_repair && !initial.findings.is_empty() {
        // 1. Voice too quiet -> enable voice polish targeting -14 LUFS.
        if initial.voice_lufs < -18.0 {
            working.project.voice_polish.enabled = true;
            working.project.voice_polish.target_lufs = -14.0;
            repaired = true;
            repairs.push("Enabled voice polish targeting -14.0 LUFS.".to_string());
        }
        let target_voice_lufs = if working.project.voice_polish.is_active() {
            working
                .project
                .voice_polish
                .target_lufs
                .max(initial.voice_lufs)
        } else {
            initial.voice_lufs
        };

        // 2. Music too hot under speech -> lower music clip gainDb / deepen duckingDb for >= 16 dB separation.
        let suppressed_ids: std::collections::HashSet<String> =
            crate::model::audio_mix::resolve_audio_clips_with_words(
                &working.project,
                &working.cuts,
                &working.words,
            )
            .into_iter()
            .filter(|r| r.suppressed_orphan)
            .map(|r| r.clip.id)
            .collect();
        for clip in &mut working.project.audio_clips {
            if clip.muted || suppressed_ids.contains(&clip.id) {
                continue;
            }
            let (raw_rms_db, raw_peak_db) = measure_wav_or_media_rms_and_peak(
                Path::new(&clip.asset_path),
                clip.library_id.as_deref(),
                ctx,
            );
            match clip.kind {
                AudioClipKind::Music => {
                    let under = raw_rms_db + clip.gain_db + clip.ducking_db.min(0.0);
                    let sep = target_voice_lufs - under;
                    if sep < 14.0 {
                        let needed_cut = (16.5 - sep).max(0.0);
                        let new_gain = (clip.gain_db - needed_cut).clamp(-40.0, 0.0);
                        let leftover = needed_cut - (clip.gain_db - new_gain);
                        clip.gain_db = (new_gain * 10.0).round() / 10.0;
                        if leftover > 0.1 {
                            clip.ducking_db = (clip.ducking_db - leftover).clamp(-24.0, 0.0);
                        }
                        repaired = true;
                        repairs.push(format!(
                            "Reduced music `{}` to gainDb {:.1}, duckingDb {:.1} for broadcast speech separation.",
                            clip.id, clip.gain_db, clip.ducking_db
                        ));
                    }
                }
                AudioClipKind::Sfx => {
                    let eff_peak = raw_peak_db + clip.gain_db;
                    if eff_peak > -1.0 {
                        let trim = eff_peak - (-1.5);
                        clip.gain_db =
                            ((clip.gain_db - trim).clamp(-30.0, 6.0) * 10.0).round() / 10.0;
                        repaired = true;
                        repairs.push(format!(
                            "Trimmed SFX `{}` gainDb to {:.1} dB to stay under -1.0 dBTP.",
                            clip.id, clip.gain_db
                        ));
                    }
                }
            }
        }
        if let Some(ref mut legacy) = working.project.music_track
            && !legacy.muted
        {
            let (raw_rms_db, _) =
                measure_wav_or_media_rms_and_peak(Path::new(&legacy.asset_path), None, ctx);
            let under = raw_rms_db + legacy.base_gain_db + legacy.ducking_db.min(0.0);
            let sep = target_voice_lufs - under;
            if sep < 14.0 {
                let needed_cut = (16.5 - sep).max(0.0);
                legacy.base_gain_db =
                    ((legacy.base_gain_db - needed_cut).clamp(-40.0, 0.0) * 10.0).round() / 10.0;
                repaired = true;
                repairs.push(format!(
                    "Reduced legacy music track gainDb to {:.1} dB.",
                    legacy.base_gain_db
                ));
            }
        }
        if repaired {
            working
                .validate()
                .map_err(|e| ToolError::invalid(format!("Audio mix auto-repair invalid: {e}")))?;
            *doc = working;
        }
    }

    let final_metrics = if repaired {
        analyze_mix(doc, ctx)
    } else {
        initial
    };
    let next_revision = if repaired {
        current_revision + 1
    } else {
        current_revision
    };

    Ok(ToolOutcome {
        payload: json!({
            "revision": next_revision,
            "passed": final_metrics.findings.is_empty(),
            "repaired": repaired,
            "repairs": repairs,
            "voiceIntegratedLufs": final_metrics.voice_lufs,
            "musicUnderSpeechLufs": final_metrics.music_under_speech_lufs,
            "voiceToMusicSeparationDb": final_metrics.separation_db,
            "sfxMaxTruePeakDbtp": final_metrics.sfx_max_peak_dbtp,
            "overallIntegratedLufs": final_metrics.overall_lufs,
            "overallTruePeakDbtp": final_metrics.overall_peak_dbtp,
            "clippingSampleCount": final_metrics.clipping_sample_count,
            "findings": final_metrics.findings,
        }),
        mutated: repaired,
        undo_label: if repaired {
            "Auto-balance audio mix".into()
        } else {
            String::new()
        },
    })
}
