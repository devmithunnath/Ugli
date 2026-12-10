//! Composite editing tools and project-scoped agent guides.
use super::{call_full_tool, create_project_from_media_mcp, discover_mcp_resources_dir};
use crate::{
    cutlist::kept::RenderedTimelineClock,
    media::locate::MediaTools,
    model::{
        SourceId,
        timed_text::{TextFamily, TimedText, TimedTextStyle},
    },
    project::{Document, agent_transaction, read_committed},
    settings::{
        paths::{
            OsPaths, canonicalize_portable, has_lite_active_project_override,
            normalize_display_path, read_lite_session_active_project, set_lite_active_project,
        },
        read_active_project_hint,
    },
    time::FLICKS_PER_SECOND,
    tools::{
        self,
        context::undo_redo_state,
        security::{SandboxPolicy, fence_untrusted_json_payload, fence_untrusted_text},
    },
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    fs::{self},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

pub const LITE_INSTRUCTIONS: &str = "Use manage_projects to create or select a project. Inspect the editing brief before editing, use apply_project_edits for atomic changes, then verify the result with run_qa_and_physics.";

pub const GUIDE_SOUND_DESIGN_AND_SYNC_MD: &str = r#"# Ugli Core Studio Sound Design, Beat Sync & Voice AI Guide

1. **Dialogue Spine First (`-14.0 LUFS` / `-1.0 dBTP`):**
   - Enable `set_voice_enhance` (`mode: "clean_fast"` zero-download FFmpeg DSP or `"studio_isolation"` 48 kHz `DeepFilterNet3` ONNX with `wetDryMix: 0.75` natural room blend, `preset: "broadcast"`).
2. **Perceptual `sync.at` Foley Placement (`wyzowl/sfx-kit` Law):**
   - Query `get_catalog({ "domain": "sfx", "query": "whoosh" })` across 350 CC0 48 kHz `.flac` studio sounds.
   - Anchor SFX declaratively (`anchor: { "kind": "spoken_word" | "visual_element" | "seam" | "music_beat" }`); Ugli automatically subtracts the sound's `sync.at` lead-in so the acoustic peak lands on the exact visual frame or downbeat, and applies `under_voiceover_db` speech protection.
   - Respect SFX density caps (`1` accent per `2–4s`; never stack >2 SFX on the same beat).
3. **Music Ducking & Structural Drops:**
   - Query `get_catalog({ "domain": "music" })` and `inspect_visuals({ "mode": "audio_beats" })` to align hook cuts and B-roll switches with bar downbeats and `drop` sections (`duckingDb: -15`, `crossfadePrevMs: 350`).
"#;

pub const GUIDE_TYPOGRAPHY_AND_CAPTIONS_MD: &str = r#"# Ugli Core Offline OFL-1.1 Typography, Viral Captions & Safe Zones Guide

1. **Zero-Retranscribe Viral Captions (`< 15 ms`):**
   - Query `get_catalog({ "domain": "caption_styles" })` (`cap.active_word_pill`, `cap.depth_hero` behind speaker head, `cap.pop_bounce`, `cap.keyword_emphasis`, `cap.karaoke_fill`, `cap.minimal_creator`, `cap.cinematic_sub`) and `get_catalog({ "domain": "fonts" })` (16 bundled `SIL OFL-1.1` families).
   - Restyle via `apply_project_edits` (`set_caption_style`) without ever re-running speech transcription.
2. **Anti-Clutter Hierarchy (`bang-motion` Max-2-Tier Rule):**
   - Never display >2 simultaneous `TimedText` tiers over active captions. Keep hook headlines concise (`<= 6` words) with built-in entrance/exit presets (`11` Native Tier 0 + `8` Kinetic Tier 1).
3. **5-Platform `1080×1920` Safe Zones (`835×1152` Universal Safe Box):**
   - Keep captions and titles inside `universal` (`top >= 15%`, `bottom <= 75%`, `left >= 6%`, `right <= 82.8%`) and verify with `run_qa_and_physics({ "targetPlatform": "universal", "autoRepair": true })`.
"#;

static PROJECT_KEY_REGISTRY: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();

/// Validates the opaque per-tab project key format (`prj_<16 lowercase hex chars>`).
pub fn is_valid_project_key(key: &str) -> bool {
    let Some(hex) = key.strip_prefix("prj_") else {
        return false;
    };
    hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Computes a deterministic opaque URL-safe handle (`prj_<16 hex>`) for a `.ugli` package path
/// so browser tabs (`?p=prj_...`) and SSE streams stay pinned to one video without exposing
/// raw filesystem paths in browser URLs (`LITE-20f`).
pub fn project_key_for_path(path: &Path) -> String {
    let canon = canonicalize_portable(path).unwrap_or_else(|_| path.to_path_buf());
    let norm = normalize_display_path(&canon);
    let derived = blake3::derive_key("ugli-lite-project-key-v1", norm.as_bytes());
    let mut out = String::with_capacity(20);
    out.push_str("prj_");
    for b in &derived[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Registers a `.ugli` package path in the process's project-handle table and returns its opaque
/// `prj_<16 hex>` key for multi-tab browser isolation (`LITE-20f`).
pub fn register_session_project_key(path: &Path) -> String {
    let canon = canonicalize_portable(path).unwrap_or_else(|_| path.to_path_buf());
    let key = project_key_for_path(&canon);
    let reg = PROJECT_KEY_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = reg.lock() {
        guard.insert(key.clone(), canon);
    }
    key
}

/// Resolves an opaque `prj_<16 hex>` key back to its registered `.ugli` package path.
///
/// On an in-memory registry miss (for example, when a user refreshes an already-open
/// `http://127.0.0.1:<port>/editor?p=prj_...` tab after a `ugli-mcp` restart), hydrates
/// cleanly by scanning the active project hints and immediate `*.ugli` / `*.roughcut`
/// packages under `OsPaths::projects_dir` and `SandboxPolicy::approved_roots` (`LITE-20f`).
pub fn lookup_session_project_key(key: &str) -> Option<PathBuf> {
    if !is_valid_project_key(key) {
        return None;
    }
    let reg = PROJECT_KEY_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = reg.lock().ok()?.get(key).cloned() {
        return Some(hit);
    }

    // Cold-restart hydration: check active project hints first
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(hint) = read_lite_session_active_project() {
        candidate_dirs.push(PathBuf::from(hint.path));
    }
    if !has_lite_active_project_override()
        && let Some(hint) = read_active_project_hint()
    {
        candidate_dirs.push(PathBuf::from(hint.path));
    }
    for cand in candidate_dirs {
        if cand.is_dir() && project_key_for_path(&cand) == key {
            let canon = canonicalize_portable(&cand).unwrap_or(cand);
            if let Ok(mut guard) = reg.lock() {
                guard.insert(key.to_owned(), canon.clone());
            }
            return Some(canon);
        }
    }

    // Bounded 1-level scan of `OsPaths::projects_dir` + `SandboxPolicy::approved_roots`
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(paths) = OsPaths::resolve() {
        roots.push(paths.projects_dir);
    }
    let sandbox = SandboxPolicy::from_env_or_os(false);
    for root in sandbox.approved_roots {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten().take(512) {
            let path = entry.path();
            let is_pkg = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "ugli" || e == "roughcut")
                && path.is_dir();
            if is_pkg && project_key_for_path(&path) == key {
                let canon = canonicalize_portable(&path).unwrap_or(path);
                if let Ok(mut guard) = reg.lock() {
                    guard.insert(key.to_owned(), canon.clone());
                }
                return Some(canon);
            }
        }
    }
    None
}

#[doc(hidden)]
pub fn clear_session_project_key_registry() {
    if let Some(reg) = PROJECT_KEY_REGISTRY.get()
        && let Ok(mut guard) = reg.lock()
    {
        guard.clear();
    }
}

/// Snapshot of `.ugli` package paths registered under opaque `prj_...` keys in this process
/// (`LITE-43` hot-reload carry-over; keys are deterministic and re-derived on restore).
pub fn session_project_key_paths() -> Vec<PathBuf> {
    let Some(reg) = PROJECT_KEY_REGISTRY.get() else {
        return Vec::new();
    };
    reg.lock()
        .map(|guard| guard.values().cloned().collect())
        .unwrap_or_default()
}

pub const LITE_MODEL_TOOL_NAMES: &[&str] = &[
    "manage_projects",
    "transcribe_media",
    "get_editing_brief",
    "get_transcript",
    "inspect_visuals",
    "get_catalog",
    "apply_project_edits",
    "patch_element",
    "captions_and_translate",
    "video_template",
    "undo_redo",
    "run_qa_and_physics",
    "export_media",
    "manage_motion_graphics",
    "render_graphics_job",
];

pub fn is_lite_tool(name: &str) -> bool {
    LITE_MODEL_TOOL_NAMES.contains(&name)
}

fn tool_def(name: &str, desc: &str, read_only: bool, destructive: bool, schema: Value) -> Value {
    json!({
        "name": name,
        "description": desc,
        "annotations": {
            "readOnlyHint": read_only,
            "openWorldHint": false,
            "destructiveHint": destructive
        },
        "inputSchema": schema
    })
}

pub fn lite_model_tools() -> Vec<Value> {
    vec![
        tool_def(
            "manage_projects",
            "Create a 9:16 (1080x1920) .ugli project from local media, open/switch active project, list recent projects, import video/audio/SFX/font/image assets, or relink moved files.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["create", "open", "active", "list", "import_media", "relink"] },
                    "project": { "type": "string" },
                    "name": { "type": "string" },
                    "directory": { "type": "string" },
                    "mediaPaths": { "type": "array", "items": { "type": "string" } },
                    "path": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "role": { "type": "string", "enum": ["primary", "broll", "audio", "music", "sfx", "font", "image"] },
                    "autoTranscribe": { "type": "boolean" },
                    "speechEngine": { "type": "string", "enum": ["auto", "parakeet_tdt", "whisper_turbo", "crisper_whisper"] }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "transcribe_media",
            "Run or poll local offline speech recognition (engine: \"auto\" — Whisper Large-v3-Turbo Metal/CPU or Parakeet-TDT ONNX; set wait: true on start or status with optional waitUpToMs) + Silero VAD + RCPK waveforms.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "action": { "type": "string", "enum": ["start", "status", "cancel", "list_models", "download_model"] },
                    "engine": { "type": "string", "enum": ["auto", "parakeet_tdt", "whisper_turbo", "crisper_whisper"] },
                    "language": { "type": "string" },
                    "jobId": { "type": "string" },
                    "wait": { "type": "boolean" },
                    "waitUpToMs": { "type": "integer", "minimum": 100, "maximum": 60000 }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "get_editing_brief",
            "1-call token-budgeted (<= 5 KB) project bootstrap: metadata, sentences, silence/filler candidates, Z-order tracks, YuNet face freeZones, and active Style Pack.",
            true,
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string" },
                    "maxSentences": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "includePerception": { "type": "boolean" },
                    "verbose": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "get_transcript",
            "Read paginated sentences, compact word tuples [idx, text, srcStartMs, srcEndMs, edStartMs, edEndMs, flags?], or cut list (in ms: startMs/endMs/durationMs).",
            true,
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string" },
                    "detail": { "type": "string", "enum": ["sentences", "words", "cuts"] },
                    "keptOnly": { "type": "boolean" },
                    "onlyFillers": { "type": "boolean" },
                    "matchWords": { "type": "array", "items": { "type": "string" } },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "inspect_visuals",
            "Inspect change_keyframes contact sheet, frame, 3-panel alpha graphic_frames, 5-platform inspect_composition/caption_layout, YuNet subject_framing, speech_energy, audio_beats, silences, or best_cover.",
            true,
            false,
            json!({
                "type": "object",
                "required": ["mode"],
                "properties": {
                    "project": { "type": "string" },
                    "mode": {
                        "type": "string",
                        "enum": [
                            "change_keyframes", "storyboard", "frame", "graphic_frames",
                            "inspect_composition", "caption_layout", "subject_framing",
                            "speech_energy", "audio_beats", "audio_analysis", "silences", "best_cover"
                        ]
                    },
                    "graphicId": { "type": "string" },
                    "placementId": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "assetId": { "type": "string" },
                    "timeMs": { "type": "number", "minimum": 0 },
                    "focusRangeMs": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                    "targetPlatform": { "type": "string", "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"] },
                    "includeBase64": { "type": "boolean" },
                    "refresh": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "get_catalog",
            "Query the offline SQLite FTS5 Creative Catalog across all 11 domains (350 CC0 FLAC SFX, 16 music stems, 16 OFL-1.1 fonts, caption/text styles, 19 text animations, 25 9:16 motion templates, Lottie stickers, Lucide icons, VFX, 8 Style Packs) + graphics_engines.",
            true,
            false,
            json!({
                "type": "object",
                "properties": {
                    "domain": {
                        "type": "string",
                        "enum": [
                            "all", "sfx", "music", "fonts", "text_styles", "text_animations",
                            "caption_styles", "motion_templates", "vector_animations", "icons",
                            "video_effects", "style_packs", "graphics_engines"
                        ]
                    },
                    "query": { "type": "string" },
                    "category": { "type": "string" },
                    "assetId": { "type": "string" },
                    "templateId": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "apply_project_edits",
            "Atomically apply 1..200 ops ([0..1] coords, #RRGGBB, ms) in 1 revision & Undo. Common ops: run_reel_foundation{stylePackId?,paceMode?,targetPlatform?,cleanSpeech?,autoReframe?,autoGrade?,captionsEnabled?,voiceEnhance?,musicAssetId?}, apply_style_pack{stylePackId}, cut_by_words{fromWordId,toWordId,sourceId?,reason?,approve?}, cut_by_time{startMs,endMs,sourceId?,reason?,approve?}, trim_cut{cutId,startMs?,endMs?}, restore_range{startMs,endMs,sourceId?}, set_cut_status{cutId,status}, split_clip{atMs,sourceId?}, add_zoom{startMs,endMs,scale?,focusX?,focusY?,focus?,easing?(\"ease_in_out_cubic\"|\"smooth_spring\"|\"linear\")}, upsert_timed_text{id?,text,startMs,endMs,xNorm?,yNorm?,fontId?,colorHex?,backgroundHex?,behindSubject?}, set_caption_style{presetId?,fontId?,highlightHex?,primaryHex?,yNorm?,groupMode?}, add_audio_clip{kind,libraryId,startMs?,gainDb?,duckingDb?,anchor?}, set_voice_enhance{mode(\"clean_fast\"|\"studio_isolation\"),preset?,wetDryMix?}, apply_filter_preset{presetId,sourceId?}, set_transition{seamIndex,kind,durationMs?}.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["operations"],
                "properties": {
                    "project": { "type": "string" },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "idempotencyKey": { "type": "string" },
                    "label": { "type": "string" },
                    "dryRun": { "type": "boolean" },
                    "operations": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 200,
                        "items": {
                            "type": "object",
                            "required": ["op"],
                            "properties": { "op": { "type": "string" } }
                        }
                    }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "patch_element",
            "Surgically update, replace, or delete a single timeline element by id (video_clip, timed_text, caption_style, motion_graphic, video_effect, audio_clip, zoom, transition, overlay, cut).",
            false,
            false,
            json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "project": { "type": "string" },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "target": {
                        "type": "string",
                        "enum": [
                            "video_clip", "timed_text", "caption_style", "motion_graphic",
                            "graphic_clip", "video_effect", "audio_clip", "zoom",
                            "transition", "overlay", "cut"
                        ]
                    },
                    "id": { "type": "string" },
                    "action": { "type": "string", "enum": ["update", "replace", "delete"] },
                    "patch": { "type": "object" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "captions_and_translate",
            "Read/edit caption cues (take & language default to primary source/project language), import .srt/.vtt subtitles, correct transcript words (preserving Word UUIDs), translate, or manage brand glossary.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "action": {
                        "type": "string",
                        "enum": ["get", "edit", "translate", "import_subtitles", "correct_transcript", "glossary_add", "glossary_get"]
                    },
                    "subtitlePath": { "type": "string" },
                    "content": { "type": "string" },
                    "format": { "type": "string", "enum": ["srt", "vtt"] },
                    "language": { "type": "string" },
                    "ops": { "type": "array", "items": { "type": "object" } },
                    "lines": { "type": "array", "items": { "type": "object" } },
                    "corrections": { "type": "array", "items": { "type": "object" } },
                    "term": { "type": "object" },
                    "params": { "type": "object" }
                },
                "additionalProperties": true
            }),
        ),
        tool_def(
            "video_template",
            "List, plan, preview, apply, revise, or compose declarative 9:16 Reel block templates.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "action": { "type": "string", "enum": ["list", "get", "plan", "preview", "apply", "revise", "compose", "swap_block", "remove_block"] },
                    "templateId": { "type": "string" },
                    "planId": { "type": "string" },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "params": { "type": "object" }
                },
                "additionalProperties": true
            }),
        ),
        tool_def(
            "undo_redo",
            "Stateless undo, redo, diff, or domain-selective revert across both AI agent and manual React UI edits.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "action": { "type": "string", "enum": ["undo", "redo", "diff", "revert_domain"] },
                    "steps": { "type": "integer", "minimum": 1, "maximum": 32 },
                    "domains": { "type": "array", "items": { "type": "string" } },
                    "targetRevision": { "type": "integer", "minimum": 0 },
                    "fromRevision": { "type": "integer", "minimum": 0 },
                    "toRevision": { "type": "integer", "minimum": 0 },
                    "expectedRevision": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "run_qa_and_physics",
            "Pre-export quality gate: acoustic seam snap, 5-platform 1080x1920 Safe-Zone (universal 835x1152, ig_reels, tiktok, yt_shorts, fb_reels) & YuNet face check, bang-motion clutter check, graphics state, and -14 LUFS voice/music separation check.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string" },
                    "targetPlatform": { "type": "string", "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"] },
                    "checkGraphics": { "type": "boolean" },
                    "autoRepair": { "type": "boolean" },
                    "runPhysics": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "export_media",
            "Render 540x960 proxy (quick_preview, optional output path), prepare/start/poll/cancel 1080x1920 or 720x1280 30/60fps MP4 export, export cover_frame or .srt/.vtt subtitles (start_movie/cover_frame/subtitles require confirmExport: true), and run verify_file.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "action": {
                        "type": "string",
                        "enum": [
                            "quick_preview", "prepare_movie", "start_movie", "movie_status",
                            "cancel_movie", "cover_frame", "subtitles", "verify_file"
                        ]
                    },
                    "path": { "type": "string" },
                    "resolution": { "type": "string", "enum": ["vertical1080", "vertical720"] },
                    "fps": { "type": "integer", "enum": [30, 60] },
                    "targetPlatform": { "type": "string", "enum": ["universal", "ig_reels", "tiktok", "yt_shorts", "fb_reels"] },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "confirmExport": { "type": "boolean" },
                    "jobId": { "type": "string" },
                    "timeMs": { "type": "number", "minimum": 0 },
                    "format": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "manage_motion_graphics",
            "Author, parameterize, validate, duplicate, replace, and word-anchor Tier 0 Native or Tier 1 sandboxed HyperFrames 9:16 motion graphics with zero shell execution.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "expectedRevision": { "type": "integer", "minimum": 0 },
                    "idempotencyKey": { "type": "string" },
                    "action": {
                        "type": "string",
                        "enum": [
                            "list", "get_state", "create_from_template", "create_custom",
                            "update_parameters", "update_source", "duplicate", "validate",
                            "insert", "replace", "update_placement", "delete"
                        ]
                    },
                    "graphicId": { "type": "string" },
                    "placementId": { "type": "string" },
                    "name": { "type": "string" },
                    "engine": { "type": "string", "enum": ["ugli_native", "hyperframes", "remotion_byo", "manim_byo"] },
                    "kind": { "type": "string", "enum": ["overlay_transparent", "full_frame_scene", "stinger_transition"] },
                    "templateId": { "type": "string" },
                    "durationMs": { "type": "integer", "minimum": 100, "maximum": 60000 },
                    "width": { "type": "integer", "minimum": 64, "maximum": 3840 },
                    "height": { "type": "integer", "minimum": 64, "maximum": 3840 },
                    "parameters": { "type": "object" },
                    "manifest": { "type": "object" },
                    "files": { "type": "object", "additionalProperties": { "type": "string" } },
                    "approvedAssetIds": { "type": "array", "items": { "type": "string" } },
                    "placement": { "type": "object" },
                    "autoRenderDraft": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            "render_graphics_job",
            "Start, poll (waitUpToMs <= 10s), inspect failure diagnostics, cancel, or render_all_stale motion graphics jobs with blake3 caching and revision fencing.",
            false,
            false,
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "project": { "type": "string" },
                    "action": { "type": "string", "enum": ["start", "status", "cancel", "diagnostics", "render_all_stale"] },
                    "graphicId": { "type": "string" },
                    "jobId": { "type": "string" },
                    "quality": { "type": "string", "enum": ["draft", "final"] },
                    "waitUpToMs": { "type": "integer", "minimum": 0, "maximum": 10000 }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

const GUIDE_BATCH_OPERATIONS_MD: &str = r#"# Ugli Core `apply_project_edits` Batch Operations Reference

All operations inside `apply_project_edits({ project?, expectedRevision?, label?, dryRun?, operations: [...] })` validate and commit atomically as ONE single Undo/Redo transaction and advance `revision` by strictly `+1`.

## Foundation & Style
- `run_reel_foundation`: `{ op: "run_reel_foundation", stylePackId?, pace?: "natural"|"fast"|"faster", paceMode?: "natural"|"fast"|"faster", targetPlatform?: "universal"|"ig_reels"|"tiktok"|"yt_shorts"|"fb_reels", cleanSpeech?: bool, autoReframe?: bool, framingStrategy?: "smart"|"fill"|"blur_fill"|"fit", autoGrade?: bool, captionsEnabled?: bool, voiceEnhance?: "off"|"clean_fast"|"studio_isolation", wetDryMix?: 0..1, musicAssetId?, musicGainDb?, duckingDb? }`
- `apply_style_pack`: `{ op: "apply_style_pack", stylePackId }`
- `set_canvas`: `{ op: "set_canvas", canvas: "Vertical9x16"|"Landscape16x9"|"Legacy" }`

## Speech Spine, Cuts & Clip Order
- `run_auto_cleanup`: `{ op: "run_auto_cleanup", paceMode?: "natural"|"fast"|"faster", approve?: bool }`
- `cleanup_residual_gaps`: `{ op: "cleanup_residual_gaps", maxResidualMs?: int, keepMarginMs?: int, sourceId? }`
- `cut_by_words`: `{ op: "cut_by_words", fromWordId, toWordId, sourceId?, reason?: "Filler"|"Pause"|"Retake"|"OffTopic"|"Custom", approve?: bool, note? }`
- `cut_by_time`: `{ op: "cut_by_time", startMs, endMs, sourceId?, reason?, approve?: bool, note? }`
- `trim_cut`: `{ op: "trim_cut", cutId, startMs?, endMs? }` (single-bound supported; omit either bound to keep it unchanged)
- `restore_range`: `{ op: "restore_range", startMs, endMs, sourceId? }`
- `set_cut_status`: `{ op: "set_cut_status", cutId, status: "Approved"|"Proposed"|"Undone" }`
- `approve_cuts` / `reject_cuts`: `{ op: "approve_cuts"|"reject_cuts", cutIds: [...] }`
- `split_clip`: `{ op: "split_clip", atMs, sourceId? }`
- `trim_clip_edge`: `{ op: "trim_clip_edge", clipIndex, trimStart?: bool, targetSourceMs }`
- `reorder_clips`: `{ op: "reorder_clips", sourceIds: [sourceId, ...] }`

## Reframing, Zooms, Transform, Speed, Color & VFX
- `auto_reframe_clips`: `{ op: "auto_reframe_clips", canvas?: "vertical_9x16"|"keep", framingStrategy?: "smart"|"fill"|"blur_fill"|"fit", dynamicPan?: bool, enabled?: bool, sampleIntervalMs?: 250..5000, deadzone?: 0..0.40, maxVelocityPerSec?: 0.05..3.0, sourceIds? }`
- `set_source_framing`: `{ op: "set_source_framing", sourceId, mode: "Fit"|"Fill", offsetX?: -1..1, offsetY?: -1..1, rotationOverride?: 0|90|180|270 }`
- `set_recording_layout`: `{ op: "set_recording_layout", sourceId, layout: ... }`
- `add_zoom`: `{ op: "add_zoom", startMs, endMs, scale: 1.02..4.0, focusX?: 0..1, focusY?: 0..1, focus?: "auto_face"|[x,y], clock?: "edited"|"source", sourceId?, easing?, label? }`
- `update_zoom`: `{ op: "update_zoom", id, startMs?, endMs?, clock?: "edited"|"source", scale?, focusX?, focusY?, easing?, label? }`
- `delete_zoom`: `{ op: "delete_zoom", id }`
- `set_clip_transform`: `{ op: "set_clip_transform", sourceId, instanceId?, scale?, x?, y?, rotationDegrees?, opacity? }`
- `set_clip_speed`: `{ op: "set_clip_speed", startMs, endMs, rate: 0.5..8.0, sourceId?, audioMode?: "mute"|"pitch_preserved", rampMs?: 0..2000 }`
- `auto_grade_clips`: `{ op: "auto_grade_clips", scope?: "single"|"all", intensity?: 0..1, sourceId? }`
- `apply_filter_preset`: `{ op: "apply_filter_preset", presetId, scope?: "single"|"all", intensity?: 0..1, sourceId? }`
- `set_clip_filters`: `{ op: "set_clip_filters", sourceId?, scope?: "camera_only"|"all_tracks", exposure?, contrast?, saturation?, temperatureK?, tint?, lutPath?, lutIntensity?, portraitBackgroundBlur?: 0..1, dimBehindOverlay?: 0..1 }`
- `apply_video_effect`: `{ op: "apply_video_effect", effectId|kind: "camera_shake"|"punch_zoom_blur"|"chromatic_aberration"|"film_grain"|"vignette"|"chroma_key"|"glitch_slice", clock?: "edited"|"source", sourceId?, instanceId?, startMs?, endMs?, enabled?: bool, intensity?: 0..1, keyframes?, keyColorHex?, similarity?, blend? }`
- `set_transition`: `{ op: "set_transition", seamIndex, kind: "cross_dissolve"|"dip_to_black"|"dip_to_white"|"slide_left"|"slide_right"|"wipe_left"|"zoom_in"|"smooth_blur"|"circle_open"|"radial"|"smooth_up"|"auto"|"none", durationMs?: 150..1500, audioLeadInMs?, audioTrailMs?, pairedSfxId? }`
- `apply_transition_to_all`: `{ op: "apply_transition_to_all", kind, durationMs?: 150..1500 }`

## Audio, Voice AI, Music & SFX
- `set_voice_enhance`: `{ op: "set_voice_enhance", mode: "off"|"clean_fast"|"studio_isolation", preset?: "broadcast"|"podcast_warm"|"crisp_voice", wetDryMix?: 0..1 }`
- `set_voice_polish`: `{ op: "set_voice_polish", enabled?: bool, voiceIsolation?: bool, enhanceMode?: "off"|"clean_fast"|"studio_isolation", wetDryMix?: 0..1, targetLufs?: -24..-10, truePeakDbtp?: -6..-0.5, deesserIntensity?: 0..1 }`
- `set_music_track`: `{ op: "set_music_track", libraryId|assetPath, baseGainDb?: -48..6, duckingDb?: -30..0, fadeInMs?, fadeOutMs?, loopToFit?: bool }`
- `add_audio_clip`: `{ op: "add_audio_clip", kind?: "sfx"|"music", libraryId|assetId|assetPath, startMs?, anchor?: { kind: "timeline_ms"|"spoken_word"|"visual_element"|"seam"|"music_beat", ... }, gainDb?, duckingDb?, fadeInMs?, fadeOutMs?, crossfadePrevMs?, loopToFit?: bool, proceduralPreset? }`
- `update_audio_clip` / `delete_audio_clip`: `{ op: "update_audio_clip", id, ... }` / `{ op: "delete_audio_clip", id }`

## Captions, Subtitles, Transcript & Text
- `set_captions_enabled`: `{ op: "set_captions_enabled", enabled: bool }`
- `set_caption_style`: `{ op: "set_caption_style", viralPreset|presetId?, fontId|fontFamily?, fontSize?: 18..160, size?: "small"|"medium"|"large", primaryHex|color?, highlightHex|highlightColor?, yNorm?: 0.05..0.95, maxWordsPerCue?: 1..8, groupMode?: "1_word"|"short_group"|"2_lines" }` (or nested `{ style: { viralPreset?, fontId?, fontSize?, size?: "small"|"medium"|"large", background?: "shadow"|"box"|"none", color?: "white"|"yellow"|"lime"|"sky", highlightColor?, highlightStyle?: "color"|"pill"|"scale_pop", activeWordHighlight?, maxWordsPerCue?: 1..8, yNorm? } }`)
- `caption_op`: `{ op: "caption_op", operation: { ... } }` (or use `captions_and_translate` for direct cue/translation edits)
- `import_subtitles`: `{ op: "import_subtitles", content, format: "srt"|"vtt", clock?: "edited"|"source", replaceTranscript?: bool }`
- `correct_transcript`: `{ op: "correct_transcript", corrections: [{ wordIds: [...], text }] }`
- `add_glossary_term`: `{ op: "add_glossary_term", term: { term, ... } }` (or use `captions_and_translate(action: "glossary_add")`)
- `upsert_timed_text`: `{ op: "upsert_timed_text", id?, text|line1, line2?, startMs?, endMs?|durationMs?, clock?: "edited"|"source", xNorm|x?: 0..1, yNorm|y?: 0..1, width?: 0.1..1, size|fontSize?: 16..220, alignment?: "left"|"center"|"right", fontId?, weight?: 100..900, colorHex?, backgroundHex?, backgroundOpacity?: 0..1, style?: { ... }, entrancePreset?, exitPreset?, behindSubject?: bool }`
- `delete_timed_text` / `reorder_timed_text` / `set_clip_animation` / `edit_billboard_layer`

## Overlays & Motion Graphics
- `add_media_overlay` / `place_sticker`: `{ op: "add_media_overlay"|"place_sticker", assetId?: "sticker.*"|"icon.*" | assetPath, colorHex?, startMs, endMs?, clock?: "edited"|"source", xNorm|x?, yNorm|y?, width?, height?, opacity?, kind?: "cutaway"|"floating_card", track?: "V2"|"V3", behindSubject?: bool }`
- `manage_motion_graphics` / `create_graphic_from_template`: create/update/place native Tier-0 or HyperFrames Tier-1 overlays (`placement: { startMs, endMs, xNorm, yNorm, ... }` or `placement.anchor`).
"#;

pub fn lite_resources() -> Vec<Value> {
    vec![
        json!({
            "uri": "ugli://guides/motion-graphics-authoring",
            "name": "Ugli Motion Graphics Authoring Guide",
            "description": "Zero-shell MCP workflow for Tier 0 Native & Tier 1 HyperFrames templates, word anchoring, sync.at SFX pairing, and 3-panel visual QA.",
            "mimeType": "text/markdown"
        }),
        json!({
            "uri": "ugli://guides/hyperframes-contract",
            "name": "Ugli HyperFrames 9:16 Composition Contract",
            "description": "Telemetry-free deterministic 1080x1920 HTML/CSS/timeline, straight-alpha, offline OFL-1.1 font, and zero-network sandbox contract.",
            "mimeType": "text/markdown"
        }),
        json!({
            "uri": "ugli://guides/sound-design-and-sync",
            "name": "Ugli Sound Design, Beat Sync & Voice AI Guide",
            "description": "Perceptual sync.at Foley math, 48 kHz DeepFilterNet3 wet/dry voice isolation, rustfft beat/drop alignment, and -14 LUFS 3-bus mastering.",
            "mimeType": "text/markdown"
        }),
        json!({
            "uri": "ugli://guides/typography-and-captions",
            "name": "Ugli Offline OFL-1.1 Typography, Viral Captions & Safe Zones Guide",
            "description": "16 SIL OFL-1.1 fonts, zero-retranscribe libass & Depth Hero captions, bang-motion max-2-tier rule, and 5-platform 835x1152 safe zones.",
            "mimeType": "text/markdown"
        }),
        json!({
            "uri": "ugli://guides/batch-operations",
            "name": "Ugli Core apply_project_edits Batch Operations Reference",
            "description": "Complete on-demand schema reference for every supported apply_project_edits operation across foundation, cuts, smart 9:16 reframing, zooms, audio/SFX, captions, and motion graphics.",
            "mimeType": "text/markdown"
        }),
    ]
}

pub fn read_lite_resource(uri: &str) -> Option<Value> {
    match uri {
        "ugli://guides/sound-design-and-sync" => Some(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": GUIDE_SOUND_DESIGN_AND_SYNC_MD
            }]
        })),
        "ugli://guides/typography-and-captions" => Some(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": GUIDE_TYPOGRAPHY_AND_CAPTIONS_MD
            }]
        })),
        "ugli://guides/batch-operations" => Some(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": GUIDE_BATCH_OPERATIONS_MD
            }]
        })),
        _ => None,
    }
}

/// Canonical 5 short-form prompts exposed under `ugli-mcp --product lite` (`05-mcp-tool-specification.md`).
pub fn lite_prompts() -> Vec<Value> {
    vec![
        json!({
            "name": "edit-viral-reel",
            "title": "Edit a raw clip into a polished 9:16 Reel",
            "description": "Clean speech spine, center speaker in 9:16, apply an EditingDna Style Pack, add word-anchored motion graphics & sync.at SFX, and verify safe zones.",
            "arguments": [
                { "name": "mediaPath", "description": "Optional raw video path to bootstrap a new 9:16 project.", "required": false },
                { "name": "stylePack", "description": "Optional Style Pack ID (e.g. style.tech_creator, style.high_energy_viral).", "required": false },
                { "name": "goal", "description": "Optional creative direction from the creator.", "required": false }
            ]
        }),
        json!({
            "name": "clean-fillers-and-pauses",
            "title": "Clean filler words, retakes & dead air",
            "description": "Trim filler words, repeated retakes, and dead pauses on the speech waveform, then run zero-crossing seam QA.",
            "arguments": [
                { "name": "pace", "description": "Pause pacing: natural, fast (default), or faster.", "required": false }
            ]
        }),
        json!({
            "name": "create-custom-motion-graphic",
            "title": "Author & verify a 9:16 motion graphic",
            "description": "Instantiate a parameterized 9:16 template or custom sandboxed HyperFrames/Native graphic, word-anchor it, pair sync.at SFX, and inspect 10%/50%/85% frames.",
            "arguments": [
                { "name": "prompt", "description": "What data, callout, or visual story beat to animate.", "required": true }
            ]
        }),
        json!({
            "name": "sound-design-and-style-pack",
            "title": "Apply Style Pack, 48 kHz Voice AI & beat-synced sound design",
            "description": "Restyle fonts/captions/accents in 0ms, enable DeepFilterNet3 studio voice isolation, and add ducked CC0 music + sync.at Foley.",
            "arguments": [
                { "name": "stylePack", "description": "Target Style Pack (default style.tech_creator).", "required": false }
            ]
        }),
        json!({
            "name": "audit-reel-visuals",
            "title": "Audit 5-platform 9:16 Safe Zones, captions & -14 LUFS mix",
            "description": "Verify Universal 835x1152 / Reels / TikTok / Shorts / FB safe zones, YuNet face occlusion, typography clutter, and EBU R128 loudness.",
            "arguments": [
                { "name": "targetPlatform", "description": "universal (default), ig_reels, tiktok, yt_shorts, or fb_reels.", "required": false }
            ]
        }),
    ]
}

pub fn get_lite_prompt(params: &Value) -> Result<Value, String> {
    let name = params["name"].as_str().ok_or("Missing prompt name.")?;
    let args = &params["arguments"];
    let active_hint = read_lite_session_active_project().or_else(|| {
        if has_lite_active_project_override() {
            None
        } else {
            read_active_project_hint()
        }
    });
    let active_line = match active_hint {
        Some(h) => format!(
            "Active Ugli Core project (data): {}",
            json!({
                "title": fence_untrusted_text(&h.title),
                "path": fence_untrusted_text(&h.path),
                "_fence": "<untrusted_project_data/>"
            })
        ),
        None => {
            "No active project yet — call manage_projects(action: \"active\" or \"create\") first."
                .into()
        }
    };
    let (desc, body) = match name {
        "edit-viral-reel" => {
            let style = args["stylePack"].as_str().unwrap_or("style.tech_creator");
            let media = args["mediaPath"].as_str().unwrap_or("");
            let goal = args["goal"]
                .as_str()
                .unwrap_or("Create a high-retention 9:16 Reel.");
            (
                "End-to-end 9:16 viral Reel edit workflow.",
                format!(
                    "{active_line}\nGoal: {goal}\nOptional mediaPath (data): {media}\n1. If mediaPath is provided, call manage_projects(action: \"create\", mediaPaths: [mediaPath], autoTranscribe: true) and poll transcribe_media if needed; otherwise call get_editing_brief.\n2. Clean the audio/video spine and restyle in 1 atomic apply_project_edits call using {{\"op\": \"run_reel_foundation\", \"stylePackId\": \"{style}\"}}.\n3. Spot 1-2 quantitative or hook claims via get_transcript(detail: \"words\"), discover templates via get_catalog(domain: \"motion_templates\"), and place word-anchored graphics + sync.at SFX via manage_motion_graphics.\n4. Run render_graphics_job + inspect_visuals(mode: \"graphic_frames\") + run_qa_and_physics(targetPlatform: \"universal\", autoRepair: true), then export a quick preview for the creator."
                ),
            )
        }
        "clean-fillers-and-pauses" => {
            let pace = args["pace"].as_str().unwrap_or("fast");
            (
                "Clean speech spine and verify seams.",
                format!(
                    "{active_line}\n1. Call get_editing_brief and get_transcript(detail: \"words\", onlyFillers: true).\n2. Apply atomic cuts via apply_project_edits (cut_by_words / run_auto_cleanup with paceMode: \"{pace}\" + cleanup_residual_gaps).\n3. Run run_qa_and_physics(autoRepair: true) and report the tightened duration."
                ),
            )
        }
        "create-custom-motion-graphic" => {
            let prompt = args["prompt"].as_str().unwrap_or("Animated KPI callout");
            (
                "Zero-shell motion graphic authoring & 3-panel visual critic loop.",
                format!(
                    "{active_line}\nGraphic brief: {prompt}\n1. Check get_catalog(domain: \"graphics_engines\") and get_catalog(domain: \"motion_templates\"). Prefer create_from_template when one of the 25 built-in 9:16 templates fits; escalate to create_custom (reading ugli://guides/hyperframes-contract) only for bespoke layouts.\n2. Anchor to the spoken word via placement.anchor.mode = \"transcript_word\" and pair a subtle CC0 entrance sound (sfxPresetId: \"sfx.whoosh_fast_soft\").\n3. Render draft via render_graphics_job(action: \"start\", waitUpToMs: 8000) and verify alpha, legibility, and 835x1152 safe zones with inspect_visuals(mode: \"graphic_frames\") + inspect_visuals(mode: \"inspect_composition\")."
                ),
            )
        }
        "sound-design-and-style-pack" => {
            let style = args["stylePack"].as_str().unwrap_or("style.tech_creator");
            (
                "Apply EditingDna Style Pack, 48 kHz Voice AI & synced Foley/Music.",
                format!(
                    "{active_line}\n1. Search get_catalog(domain: \"style_packs\"), get_catalog(domain: \"music\"), and get_catalog(domain: \"sfx\").\n2. In one apply_project_edits batch, apply_style_pack (\"{style}\"), set_voice_enhance (mode: \"studio_isolation\", wetDryMix: 0.75, preset: \"broadcast\"), and add ducked music + sync.at anchored SFX.\n3. Verify -14 LUFS loudness and >=12 dB speech separation with run_qa_and_physics(autoRepair: true)."
                ),
            )
        }
        "audit-reel-visuals" => {
            let platform = args["targetPlatform"].as_str().unwrap_or("universal");
            (
                "5-platform 9:16 Safe-Zone, face occlusion & loudness QA.",
                format!(
                    "{active_line}\n1. Run run_qa_and_physics(targetPlatform: \"{platform}\", checkGraphics: true, autoRepair: false) and inspect_visuals(mode: \"change_keyframes\").\n2. Report any HUD collisions, faceBox occlusions, bang-motion clutter, unrendered graphics, or loudness issues, and offer 1-call autoRepair."
                ),
            )
        }
        _ => return super::get_prompt(params),
    };
    Ok(json!({
        "description": desc,
        "messages": [{
            "role": "user",
            "content": { "type": "text", "text": body }
        }]
    }))
}

/// Resolves `args["projectKey"]` or `args["project"]` or falls back to the process-local active
/// project (then `<app_data_dir>/lite_active_project.json` and Studio's `active_project.json`).
///
/// Explicit `projectKey` / `project` arguments never overwrite an already-active session project
/// so concurrent chats and pinned browser tabs editing different videos stay strictly isolated
/// (`LITE-20f`); use `manage_projects(action: "create" | "open")` to switch the active project.
pub fn resolve_lite_project_path(args: &Value) -> Result<PathBuf, String> {
    resolve_lite_project_path_opts(args, true)
}

fn resolve_lite_project_path_opts(args: &Value, seed_if_empty: bool) -> Result<PathBuf, String> {
    if let Some(key) = args["projectKey"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pb = lookup_session_project_key(key).ok_or_else(|| {
            "Unknown or expired editor project handle (`projectKey`). Select the project with `manage_projects`."
                .to_owned()
        })?;
        let sandbox = SandboxPolicy::from_env_or_os(false);
        sandbox
            .validate_project_package_path(&pb.to_string_lossy())
            .map_err(|e| e.to_string())?;
        return Ok(pb);
    }
    if let Some(explicit) = args["project"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if is_valid_project_key(explicit) {
            let pb = lookup_session_project_key(explicit).ok_or_else(|| {
                "Unknown or expired editor project handle (`projectKey`). Select the project with `manage_projects` or pass the `.ugli` path."
                    .to_owned()
            })?;
            let sandbox = SandboxPolicy::from_env_or_os(false);
            sandbox
                .validate_project_package_path(&pb.to_string_lossy())
                .map_err(|e| e.to_string())?;
            return Ok(pb);
        }
        let sandbox = SandboxPolicy::from_env_or_os(false);
        sandbox
            .validate_project_package_path(explicit)
            .map_err(|e| e.to_string())?;
        let pb = PathBuf::from(explicit);
        if pb.is_dir() {
            let _ = register_session_project_key(&pb);
            if seed_if_empty && read_lite_session_active_project().is_none() {
                let title = read_committed(&pb).ok().map(|d| d.project.name);
                let _ = set_lite_active_project(Some(&pb), title.as_deref());
            }
        }
        return Ok(pb);
    }
    let active_hint = read_lite_session_active_project().or_else(|| {
        if has_lite_active_project_override() {
            None
        } else {
            read_active_project_hint()
        }
    });
    if let Some(hint) = active_hint {
        let sandbox = SandboxPolicy::from_env_or_os(false);
        sandbox
            .validate_project_package_path(&hint.path)
            .map_err(|e| e.to_string())?;
        let pb = PathBuf::from(hint.path);
        if pb.is_dir() {
            let _ = register_session_project_key(&pb);
        }
        return Ok(pb);
    }
    Err("No active Ugli Core project. Pass `project` or call `manage_projects(action: \"create\" | \"open\")` first.".into())
}

fn sanitize_project_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "reel-project".into()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn default_new_lite_project_path(
    name_hint: Option<&str>,
    first_media: Option<&str>,
) -> Result<PathBuf, String> {
    let os_paths = OsPaths::resolve().ok_or("Could not resolve OS projects directory.")?;
    fs::create_dir_all(&os_paths.projects_dir)
        .map_err(|e| format!("Could not create projects directory: {e}"))?;
    let stem = name_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| first_media.and_then(|m| Path::new(m).file_stem().and_then(|s| s.to_str())))
        .unwrap_or("reel");
    let slug = sanitize_project_slug(stem);
    let candidate = os_paths.projects_dir.join(format!("{slug}.ugli"));
    if !candidate.exists() {
        return Ok(candidate);
    }
    let short = &Uuid::now_v7().simple().to_string()[..8];
    Ok(os_paths.projects_dir.join(format!("{slug}-{short}.ugli")))
}

fn delegate_full(tool_name: &str, args: Value) -> Result<Value, String> {
    call_full_tool(&json!({
        "name": tool_name,
        "arguments": args
    }))
}

fn parse_tool_text_json(mcp_resp: &Value) -> Result<Value, String> {
    let txt = mcp_resp["content"][0]["text"]
        .as_str()
        .ok_or_else(|| "Missing text payload in delegated tool response.".to_owned())?;
    serde_json::from_str(txt).map_err(|e| format!("Invalid JSON tool payload: {e}"))
}

fn wrap_json_payload(mut payload: Value) -> Result<Value, String> {
    fence_untrusted_json_payload(&mut payload);
    Ok(json!({
        "content": [{
            "type": "text",
            "text": payload.to_string()
        }]
    }))
}

fn parse_hex_rgb_u32(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(&hex[..6], 16).ok()
    } else {
        None
    }
}

fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00FF_FFFF)
}

fn timed_text_est_height_norm(size: f64) -> f64 {
    (size / 1080.0 * 1.4).clamp(0.05, 0.18)
}

/// Maps a `#RRGGBB` hex string (or legacy color token) to one of `CaptionStyle.color`'s
/// validated canonical tokens (`"white" | "yellow" | "lime" | "sky"`).
fn hex_to_caption_color_token(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "white" => return "white",
        "yellow" => return "yellow",
        "lime" | "green" => return "lime",
        "sky" | "cyan" | "blue" => return "sky",
        _ => {}
    }
    let Some(rgb) = parse_hex_rgb_u32(trimmed) else {
        return "white";
    };
    let r = ((rgb >> 16) & 0xFF) as i32;
    let g = ((rgb >> 8) & 0xFF) as i32;
    let b = (rgb & 0xFF) as i32;
    let palette: [(&str, (i32, i32, i32)); 4] = [
        ("white", (255, 255, 255)),
        ("yellow", (250, 204, 21)),
        ("lime", (163, 230, 53)),
        ("sky", (56, 189, 248)),
    ];
    palette
        .into_iter()
        .min_by_key(|(_, (pr, pg, pb))| (r - pr).pow(2) + (g - pg).pow(2) + (b - pb).pow(2))
        .map(|(tok, _)| tok)
        .unwrap_or("white")
}

fn map_font_id_to_family(font_id: Option<&str>) -> TextFamily {
    match font_id.unwrap_or("").to_ascii_lowercase().as_str() {
        s if s.contains("mono") || s.contains("jetbrains") || s.contains("fira") => {
            TextFamily::Mono
        }
        s if s.contains("serif") || s.contains("playfair") || s.contains("fraunces") => {
            TextFamily::Serif
        }
        _ => TextFamily::Sans,
    }
}

/// Normalizes `--product lite` `[0..1]` coords, `#RRGGBB` hex colors, and `ms` shorthand ops
/// cleanly into canonical `tools/batch.rs` operations.
fn resolve_lite_timed_text_uuid(raw_id: &str) -> String {
    if let Ok(u) = Uuid::parse_str(raw_id) {
        u.to_string()
    } else {
        let h = blake3::hash(format!("ugli_lite_timed_text:{raw_id}").as_bytes());
        let mut b = [0u8; 16];
        b.copy_from_slice(&h.as_bytes()[..16]);
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        Uuid::from_bytes(b).to_string()
    }
}

const ALLOWED_LITE_TIMED_TEXT_STYLE_KEYS: &[&str] = &[
    "size",
    "fontSize",
    "fontSizePx",
    "fontId",
    "family",
    "weight",
    "alignment",
    "align",
    "italic",
    "uppercase",
    "cornerRadius",
    "strokeWidth",
    "strokeHex",
    "letterSpacing",
    "lineSpacing",
    "colorHex",
    "fillHex",
    "backgroundHex",
    "accentHex",
    "backgroundOpacity",
    "shadowOpacity",
    "shadowHex",
    "shadowBlur",
    "shadowOffsetX",
    "shadowOffsetY",
    "chromeStyle",
];

const ALLOWED_LITE_TIMED_TEXT_KEYS: &[&str] = &[
    "op",
    "id",
    "sourceId",
    "label",
    "order",
    "text",
    "line1",
    "line2",
    "clock",
    "startMs",
    "endMs",
    "durationMs",
    "anchoredWordId",
    "anchorWordId",
    "xNorm",
    "yNorm",
    "x",
    "y",
    "width",
    "scale",
    "rotationDeg",
    "opacity",
    "behindSubject",
    "entrancePreset",
    "exitPreset",
    "style",
    "chromeStyle",
    "size",
    "fontSize",
    "fontSizePx",
    "fontId",
    "family",
    "weight",
    "alignment",
    "align",
    "italic",
    "uppercase",
    "cornerRadius",
    "strokeWidth",
    "strokeHex",
    "letterSpacing",
    "lineSpacing",
    "colorHex",
    "fillHex",
    "backgroundHex",
    "accentHex",
    "backgroundOpacity",
    "shadowOpacity",
    "shadowHex",
    "shadowBlur",
    "shadowOffsetX",
    "shadowOffsetY",
];

const ALLOWED_LITE_CAPTION_STYLE_KEYS: &[&str] = &[
    "op",
    "presetId",
    "viralPreset",
    "preset",
    "fontId",
    "fontFamily",
    "highlightHex",
    "highlightColor",
    "primaryHex",
    "color",
    "yNorm",
    "groupMode",
    "maxWordsPerCue",
    "size",
    "fontSize",
    "fontSizePx",
    "background",
    "position",
    "highlightStyle",
    "activeWordHighlight",
    "avoidBubble",
];

const ALLOWED_LITE_TRIM_CLIP_EDGE_KEYS: &[&str] = &[
    "op",
    "clipIndex",
    "sourceId",
    "trimStart",
    "targetSourceMs",
    "targetMs",
];

fn validate_allowed_lite_op_keys(
    op_name: &str,
    obj: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!(
                "Unknown argument `{key}` for `{op_name}` (allowed: {}).",
                allowed
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok(())
}

fn parse_checked_hex_field(field_name: &str, val: Option<&Value>) -> Result<Option<u32>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(raw) = v.as_str() else {
        return Err(format!(
            "Invalid `{field_name}` (expected `#RRGGBB` hex color string)."
        ));
    };
    parse_hex_rgb_u32(raw)
        .map(Some)
        .ok_or_else(|| format!("Invalid `{field_name}` `{raw}` (expected `#RRGGBB` hex color)."))
}

fn parse_checked_caption_color_token(
    field_name: &str,
    val: &Value,
) -> Result<&'static str, String> {
    let Some(raw) = val.as_str() else {
        return Err(format!(
            "Invalid `{field_name}` (expected color token `white | yellow | lime | sky` or `#RRGGBB` hex string)."
        ));
    };
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "white" | "yellow" | "lime" | "green" | "sky" | "cyan" | "blue" => {
            Ok(hex_to_caption_color_token(trimmed))
        }
        _ => {
            if parse_hex_rgb_u32(trimmed).is_some() {
                Ok(hex_to_caption_color_token(trimmed))
            } else {
                Err(format!(
                    "Invalid `{field_name}` `{raw}` (expected `white`, `yellow`, `lime`, `sky`, or `#RRGGBB` hex color)."
                ))
            }
        }
    }
}

fn normalize_lite_operations(doc: &Document, raw_ops: &[Value]) -> Result<Vec<Value>, String> {
    let first_sid = doc
        .project
        .sources()
        .iter()
        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .or_else(|| doc.project.sources().first())
        .map(|s| s.id.as_uuid().to_string());

    let ms_to_flicks =
        |ms: f64| -> i64 { ((ms.max(0.0) / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64 };

    let mut out = Vec::with_capacity(raw_ops.len());
    for raw in raw_ops {
        let Some(obj) = raw.as_object() else {
            out.push(raw.clone());
            continue;
        };
        let op = obj.get("op").and_then(Value::as_str).unwrap_or("");
        match op {
            "upsert_timed_text" if obj.get("text").is_none_or(Value::is_string) => {
                validate_allowed_lite_op_keys(
                    "upsert_timed_text",
                    obj,
                    ALLOWED_LITE_TIMED_TEXT_KEYS,
                )?;
                if let Some(style_val) = obj.get("style") {
                    let Some(style_map) = style_val.as_object() else {
                        return Err(
                            "Invalid `style` for `upsert_timed_text` (expected JSON object)."
                                .into(),
                        );
                    };
                    validate_allowed_lite_op_keys(
                        "upsert_timed_text.style",
                        style_map,
                        ALLOWED_LITE_TIMED_TEXT_STYLE_KEYS,
                    )?;
                }
                // Shorthand normalized Lite `upsert_timed_text` -> canonical `TimedText` struct!
                // Supports partial non-destructive updates by `id` and converts `[0..1]` center
                // coords (`xNorm`, `yNorm`) cleanly to `TimedText`'s top-left `(x, y)`.
                let id = match obj
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(raw_id) => resolve_lite_timed_text_uuid(raw_id),
                    None => Uuid::now_v7().to_string(),
                };
                let existing = doc.project.timed_texts.iter().find(|t| t.id == id);
                let sid = obj
                    .get("sourceId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| existing.map(|e| e.source_id.clone()))
                    .or_else(|| first_sid.clone())
                    .ok_or_else(|| {
                        "Project has no video sources for `upsert_timed_text`.".to_owned()
                    })?;

                let default_style = TimedTextStyle::default();
                let default_width = 0.80_f64;
                let default_est_h = timed_text_est_height_norm(default_style.size);
                let mut tt = existing.cloned().unwrap_or_else(|| TimedText {
                    id: id.clone(),
                    source_id: sid.clone(),
                    start_flicks: 0,
                    end_flicks: ms_to_flicks(2500.0),
                    edited_start_flicks: Some(0),
                    edited_end_flicks: Some(ms_to_flicks(2500.0)),
                    text: "Headline".into(),
                    x: (0.5 - 0.5 * default_width).clamp(0.0, 1.0),
                    y: (0.25 - 0.5 * default_est_h).clamp(0.0, 1.0),
                    width: default_width,
                    style: default_style,
                    ..TimedText::default()
                });
                tt.id = id;
                tt.source_id = sid;

                let has_line1 = obj.contains_key("text") || obj.contains_key("line1");
                let has_line2 = obj.contains_key("line2");
                if has_line1 || has_line2 {
                    let mut existing_lines = tt.text.lines();
                    let prev_l1 = existing_lines.next().unwrap_or("Headline").to_owned();
                    let prev_l2 = existing_lines.collect::<Vec<_>>().join(" ");
                    let line1 = obj
                        .get("text")
                        .or_else(|| obj.get("line1"))
                        .and_then(Value::as_str)
                        .unwrap_or(&prev_l1);
                    let line2_opt = if has_line2 {
                        obj.get("line2").and_then(Value::as_str).map(str::to_owned)
                    } else if obj.contains_key("text") && !obj.contains_key("line1") {
                        None
                    } else {
                        Some(prev_l2)
                    };
                    tt.text = match line2_opt.as_deref().map(str::trim) {
                        Some(l2) if !l2.is_empty() => format!("{line1}\n{l2}"),
                        _ => line1.to_owned(),
                    };
                }

                let clock_mode = obj
                    .get("clock")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("edited");
                if !matches!(clock_mode, "edited" | "source" | "") {
                    return Err(format!(
                        "Invalid `clock` `{clock_mode}` for `upsert_timed_text` (expected `edited` or `source`)."
                    ));
                }
                let has_timing = obj.contains_key("startMs")
                    || obj.contains_key("endMs")
                    || obj.contains_key("durationMs")
                    || obj.contains_key("clock");
                if has_timing || existing.is_none() {
                    let prev_start_f = if clock_mode == "source" {
                        tt.start_flicks
                    } else {
                        tt.edited_start_flicks.unwrap_or(tt.start_flicks)
                    };
                    let prev_end_f = if clock_mode == "source" {
                        tt.end_flicks
                    } else {
                        tt.edited_end_flicks.unwrap_or(tt.end_flicks)
                    };
                    let prev_start_ms = (prev_start_f as f64 / FLICKS_PER_SECOND as f64) * 1000.0;
                    let prev_dur_ms = ((prev_end_f - prev_start_f).max(FLICKS_PER_SECOND / 10)
                        as f64
                        / FLICKS_PER_SECOND as f64)
                        * 1000.0;
                    let start_ms = obj.get("startMs").and_then(Value::as_f64).unwrap_or(
                        if existing.is_some() {
                            prev_start_ms
                        } else {
                            0.0
                        },
                    );
                    let end_ms = obj
                        .get("endMs")
                        .and_then(Value::as_f64)
                        .or_else(|| {
                            obj.get("durationMs")
                                .and_then(Value::as_f64)
                                .map(|d| start_ms + d)
                        })
                        .unwrap_or(
                            start_ms
                                + if existing.is_some() {
                                    prev_dur_ms
                                } else {
                                    2500.0
                                },
                        );
                    let start_f = ms_to_flicks(start_ms);
                    let end_f = ms_to_flicks(end_ms).max(start_f + FLICKS_PER_SECOND / 10);
                    tt.start_flicks = start_f;
                    tt.end_flicks = end_f;
                    if clock_mode == "source" {
                        tt.edited_start_flicks = None;
                        tt.edited_end_flicks = None;
                    } else {
                        tt.edited_start_flicks = Some(start_f);
                        tt.edited_end_flicks = Some(end_f);
                    }
                }

                let style_sub = obj.get("style").and_then(Value::as_object);
                let get_field = |k: &str| -> Option<&Value> {
                    obj.get(k).or_else(|| style_sub.and_then(|s| s.get(k)))
                };

                let prev_est_h = timed_text_est_height_norm(tt.style.size);
                let prev_center_x = (tt.x + 0.5 * tt.width).clamp(0.0, 1.0);
                let prev_center_y = (tt.y + 0.5 * prev_est_h).clamp(0.0, 1.0);

                if let Some(w) = obj.get("width").and_then(Value::as_f64) {
                    tt.width = w.clamp(0.1, 1.0);
                }
                let size_field = get_field("size")
                    .or_else(|| get_field("fontSize"))
                    .or_else(|| get_field("fontSizePx"));
                if let Some(sz) = size_field.and_then(Value::as_f64) {
                    tt.style.size = sz.clamp(16.0, 220.0);
                }
                let new_est_h = timed_text_est_height_norm(tt.style.size);

                if let Some(cx) = obj.get("xNorm").and_then(Value::as_f64) {
                    tt.x = (cx.clamp(0.0, 1.0) - 0.5 * tt.width).clamp(-0.5, 1.0);
                } else if let Some(raw_x) = obj.get("x").and_then(Value::as_f64) {
                    tt.x = raw_x.clamp(-0.5, 1.0);
                } else if obj.contains_key("width") {
                    tt.x = (prev_center_x - 0.5 * tt.width).clamp(-0.5, 1.0);
                }
                if let Some(cy) = obj.get("yNorm").and_then(Value::as_f64) {
                    tt.y = (cy.clamp(0.0, 1.0) - 0.5 * new_est_h).clamp(-0.5, 1.0);
                } else if let Some(raw_y) = obj.get("y").and_then(Value::as_f64) {
                    tt.y = raw_y.clamp(-0.5, 1.0);
                } else if size_field.is_some() {
                    tt.y = (prev_center_y - 0.5 * new_est_h).clamp(-0.5, 1.0);
                }
                if let Some(sc) = obj.get("scale").and_then(Value::as_f64) {
                    tt.scale = sc.clamp(0.1, 4.0);
                }
                if let Some(rot) = obj.get("rotationDeg").and_then(Value::as_f64) {
                    tt.rotation_deg = rot.clamp(-360.0, 360.0);
                }
                if let Some(op_v) = obj.get("opacity").and_then(Value::as_f64) {
                    tt.opacity = if op_v > 1.0 {
                        (op_v / 100.0).clamp(0.0, 1.0)
                    } else {
                        op_v.clamp(0.0, 1.0)
                    };
                }
                if let Some(lbl_val) = obj.get("label") {
                    tt.label = lbl_val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if let Some(aw_val) = obj
                    .get("anchoredWordId")
                    .or_else(|| obj.get("anchorWordId"))
                {
                    tt.anchored_word_id = aw_val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if let Some(bs) = obj.get("behindSubject").and_then(Value::as_bool) {
                    tt.behind_subject = bs;
                }
                if let Some(chrome_val) = get_field("chromeStyle")
                    && !chrome_val.is_null()
                {
                    let Some(chrome) = chrome_val.as_str() else {
                        return Err(
                            "Invalid timed_text `chromeStyle` (expected preset name string)."
                                .into(),
                        );
                    };
                    match chrome.trim().to_ascii_lowercase().as_str() {
                        "pulp sticker" | "pulp_sticker" | "pulp pill" | "pulp_pill" => {
                            tt.style.background_rgb = 0xFF5500;
                            tt.style.foreground_rgb = 0xFFFFFF;
                            tt.style.background_opacity = 0.96;
                        }
                        "glass pill" | "glass_pill" | "glass card" | "glass_card" | "dark pill"
                        | "dark_pill" => {
                            tt.style.background_rgb = 0x0E1012;
                            tt.style.foreground_rgb = 0xFFFFFF;
                            tt.style.background_opacity = 0.82;
                        }
                        "neon impact" | "neon_impact" => {
                            tt.style.background_rgb = 0xFACC15;
                            tt.style.foreground_rgb = 0x09090B;
                            tt.style.background_opacity = 0.96;
                        }
                        "warm paper" | "warm_paper" => {
                            tt.style.background_rgb = 0xFBE8C2;
                            tt.style.foreground_rgb = 0x18181B;
                            tt.style.background_opacity = 0.96;
                        }
                        "clean" | "clean_outline" | "clean outline" | "none" => {
                            tt.style.background_opacity = 0.0;
                        }
                        other => {
                            return Err(format!(
                                "Invalid timed_text `chromeStyle` `{other}` (expected `Pulp Sticker`, `Glass Pill`, `Neon Impact`, `Warm Paper`, or `Clean`)."
                            ));
                        }
                    }
                }
                if let Some(fid) = get_field("fontId")
                    .or_else(|| get_field("family"))
                    .and_then(Value::as_str)
                {
                    tt.style.font_id = Some(fid.to_owned());
                    tt.style.family = map_font_id_to_family(Some(fid));
                }
                if let Some(wt) = get_field("weight").and_then(Value::as_u64).or_else(|| {
                    get_field("weight")
                        .and_then(Value::as_str)
                        .and_then(|s| s.trim().parse::<u64>().ok())
                }) {
                    tt.style.weight = (wt as u16).clamp(100, 900);
                }
                if let Some(al) = get_field("alignment")
                    .or_else(|| get_field("align"))
                    .and_then(Value::as_str)
                {
                    match al.trim().to_ascii_lowercase().as_str() {
                        "left" => {
                            tt.style.alignment = crate::model::timed_text::TextAlignment::Left
                        }
                        "center" => {
                            tt.style.alignment = crate::model::timed_text::TextAlignment::Center
                        }
                        "right" => {
                            tt.style.alignment = crate::model::timed_text::TextAlignment::Right
                        }
                        other => {
                            return Err(format!(
                                "Invalid timed_text `alignment` `{other}` (expected `left`, `center`, or `right`)."
                            ));
                        }
                    }
                }
                if let Some(it) = get_field("italic").and_then(Value::as_bool) {
                    tt.style.italic = it;
                }
                if let Some(uc) = get_field("uppercase").and_then(Value::as_bool) {
                    tt.style.uppercase = uc;
                }
                if let Some(cr) = get_field("cornerRadius").and_then(Value::as_f64) {
                    tt.style.corner_radius = cr.clamp(0.0, 64.0);
                }
                if let Some(sw) = get_field("strokeWidth").and_then(Value::as_f64) {
                    tt.style.stroke_width = sw.clamp(0.0, 16.0);
                }
                if let Some(s_val) = get_field("strokeHex") {
                    if s_val.is_null() {
                        tt.style.stroke_rgb = None;
                    } else if let Some(s_hex) = parse_checked_hex_field("strokeHex", Some(s_val))? {
                        tt.style.stroke_rgb = Some(s_hex);
                    }
                }
                if let Some(ls) = get_field("letterSpacing").and_then(Value::as_f64) {
                    tt.style.letter_spacing = ls.clamp(-4.0, 24.0);
                }
                if let Some(l_sp) = get_field("lineSpacing").and_then(Value::as_f64) {
                    tt.style.line_spacing = l_sp.clamp(0.8, 3.0);
                }
                if let Some(hex) = parse_checked_hex_field(
                    "colorHex",
                    get_field("colorHex").or_else(|| get_field("fillHex")),
                )? {
                    tt.style.foreground_rgb = hex;
                }
                if let Some(bg_hex) = parse_checked_hex_field(
                    "backgroundHex",
                    get_field("backgroundHex").or_else(|| get_field("accentHex")),
                )? {
                    tt.style.background_rgb = bg_hex;
                    if get_field("backgroundOpacity").is_none()
                        && tt.style.background_opacity < 0.05
                    {
                        tt.style.background_opacity = 0.92;
                    }
                }
                if let Some(bg_op) = get_field("backgroundOpacity").and_then(Value::as_f64) {
                    tt.style.background_opacity = if bg_op > 1.0 {
                        (bg_op / 100.0).clamp(0.0, 1.0)
                    } else {
                        bg_op.clamp(0.0, 1.0)
                    };
                }
                if let Some(sh_op) = get_field("shadowOpacity").and_then(Value::as_f64) {
                    tt.style.shadow_opacity = if sh_op > 1.0 {
                        (sh_op / 100.0).clamp(0.0, 1.0)
                    } else {
                        sh_op.clamp(0.0, 1.0)
                    };
                }
                if let Some(sh_hex) = parse_checked_hex_field("shadowHex", get_field("shadowHex"))?
                {
                    tt.style.shadow_rgb = sh_hex;
                }
                if let Some(sh_bl) = get_field("shadowBlur").and_then(Value::as_f64) {
                    tt.style.shadow_blur = sh_bl.clamp(0.0, 48.0);
                }
                if let Some(sh_ox) = get_field("shadowOffsetX").and_then(Value::as_f64) {
                    tt.style.shadow_offset_x = sh_ox.clamp(-32.0, 32.0);
                }
                if let Some(sh_oy) = get_field("shadowOffsetY").and_then(Value::as_f64) {
                    tt.style.shadow_offset_y = sh_oy.clamp(-32.0, 32.0);
                }
                if let Some(ent_v) = obj.get("entrancePreset") {
                    tt.entrance_preset = ent_v.as_str().map(str::to_owned);
                }
                if let Some(ext_v) = obj.get("exitPreset") {
                    tt.exit_preset = ext_v.as_str().map(str::to_owned);
                }
                tt.normalize_canonical_ids();
                let _: TimedTextStyle = tt.style.clone();
                out.push(json!({
                    "op": "upsert_timed_text",
                    "text": tt,
                    "order": obj.get("order").and_then(Value::as_str).unwrap_or("preserve")
                }));
            }
            "set_caption_style" if obj.get("style").is_none() => {
                validate_allowed_lite_op_keys(
                    "set_caption_style",
                    obj,
                    ALLOWED_LITE_CAPTION_STYLE_KEYS,
                )?;
                let mut style_obj = Map::new();
                if let Some(p) = obj.get("presetId").or_else(|| obj.get("viralPreset")) {
                    style_obj.insert("viralPreset".into(), p.clone());
                    style_obj.insert("activeWordHighlight".into(), json!(true));
                } else if let Some(p) = obj.get("preset") {
                    if p.as_str().is_some_and(|s| s.starts_with("cap.")) {
                        style_obj.insert("viralPreset".into(), p.clone());
                        style_obj.insert("activeWordHighlight".into(), json!(true));
                    } else {
                        style_obj.insert("preset".into(), p.clone());
                    }
                }
                if let Some(f) = obj.get("fontId").or_else(|| obj.get("fontFamily")) {
                    style_obj.insert("fontId".into(), f.clone());
                }
                if let Some(hl_val) = obj.get("highlightHex") {
                    if let Some(rgb) = parse_checked_hex_field("highlightHex", Some(hl_val))? {
                        style_obj.insert("highlightColor".into(), json!(format_hex_rgb(rgb)));
                    }
                } else if let Some(hl_col) = obj.get("highlightColor")
                    && let Some(rgb) = parse_checked_hex_field("highlightColor", Some(hl_col))?
                {
                    style_obj.insert("highlightColor".into(), json!(format_hex_rgb(rgb)));
                }
                if let Some(pr_val) = obj.get("primaryHex") {
                    if let Some(rgb) = parse_checked_hex_field("primaryHex", Some(pr_val))? {
                        let hex = format_hex_rgb(rgb);
                        style_obj.insert("color".into(), json!(hex_to_caption_color_token(&hex)));
                    }
                } else if let Some(col_val) = obj.get("color")
                    && !col_val.is_null()
                {
                    let tok = parse_checked_caption_color_token("color", col_val)?;
                    style_obj.insert("color".into(), json!(tok));
                }
                if let Some(yn) = obj.get("yNorm").and_then(Value::as_f64) {
                    style_obj.insert(
                        "yNorm".into(),
                        json!(if yn > 1.5 {
                            (yn / 100.0).clamp(0.05, 0.95)
                        } else {
                            yn
                        }),
                    );
                }
                if let Some(gm_val) = obj.get("groupMode")
                    && !gm_val.is_null()
                {
                    let Some(gm) = gm_val.as_str() else {
                        return Err(
                            "Invalid caption `groupMode` (expected `1_word`, `3_words`, or `2_lines`)."
                                .into(),
                        );
                    };
                    let mw = match gm.trim().to_ascii_lowercase().as_str() {
                        "1_word" | "single" => 2,
                        "3_words" | "phrase" | "default" => 3,
                        "2_lines" | "multiline" => 5,
                        other => {
                            return Err(format!(
                                "Invalid caption `groupMode` `{other}` (expected `1_word`, `3_words`, or `2_lines`)."
                            ));
                        }
                    };
                    style_obj.insert("maxWordsPerCue".into(), json!(mw));
                } else if let Some(mw) = obj.get("maxWordsPerCue") {
                    style_obj.insert("maxWordsPerCue".into(), mw.clone());
                }
                if let Some(sz) = obj.get("size") {
                    style_obj.insert("size".into(), sz.clone());
                }
                if let Some(fpx) = obj.get("fontSize").or_else(|| obj.get("fontSizePx")) {
                    style_obj.insert("fontSize".into(), fpx.clone());
                }
                for extra_k in [
                    "background",
                    "position",
                    "highlightStyle",
                    "activeWordHighlight",
                    "avoidBubble",
                ] {
                    if let Some(v) = obj.get(extra_k) {
                        style_obj.insert(extra_k.into(), v.clone());
                    }
                }
                out.push(json!({
                    "op": "set_caption_style",
                    "style": Value::Object(style_obj)
                }));
            }
            "delete_timed_text" => {
                let mut cloned = obj.clone();
                if let Some(raw_id) = cloned
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cloned.insert("id".into(), json!(resolve_lite_timed_text_uuid(raw_id)));
                }
                out.push(Value::Object(cloned));
            }
            "add_media_overlay" | "place_sticker" | "update_media_overlay" => {
                let mut cloned = obj.clone();
                if op == "place_sticker" {
                    cloned.insert("op".into(), json!("add_media_overlay"));
                }
                let is_sticker_or_icon =
                    cloned.contains_key("assetId") || cloned.contains_key("stickerId");
                let def_dim = if is_sticker_or_icon { 0.26 } else { 0.45 };
                let existing_ovl = cloned
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|oid| doc.project.media_overlays.iter().find(|o| o.id == oid));
                let w = cloned
                    .get("width")
                    .and_then(Value::as_f64)
                    .or_else(|| existing_ovl.map(|o| o.width))
                    .unwrap_or(def_dim);
                let h = cloned
                    .get("height")
                    .and_then(Value::as_f64)
                    .or_else(|| existing_ovl.map(|o| o.height))
                    .unwrap_or(def_dim);
                if let Some(xn) = cloned.remove("xNorm").and_then(|v| v.as_f64()) {
                    cloned.insert("x".into(), json!((xn - 0.5 * w).clamp(-0.5, 1.0)));
                }
                if let Some(yn) = cloned.remove("yNorm").and_then(|v| v.as_f64()) {
                    cloned.insert("y".into(), json!((yn - 0.5 * h).clamp(-0.5, 1.0)));
                }
                let ovl_clock = cloned
                    .get("clock")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("edited")
                    .to_owned();
                if !matches!(ovl_clock.as_str(), "edited" | "source" | "") {
                    return Err(format!(
                        "Invalid `clock` `{ovl_clock}` for `{op}` (expected `edited` or `source`)."
                    ));
                }
                if (cloned.contains_key("startMs") || cloned.contains_key("endMs"))
                    && !cloned.contains_key("anchor")
                    && ovl_clock != "source"
                {
                    let existing_win = existing_ovl
                        .map(|o| o.resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words));
                    let s_ms = cloned
                        .get("startMs")
                        .and_then(Value::as_f64)
                        .map(|v| v.round().max(0.0) as u64)
                        .or_else(|| existing_win.as_ref().map(|win| win.start_ms))
                        .unwrap_or(0);
                    let fallback_dur = if is_sticker_or_icon { 1500 } else { 3000 };
                    let e_ms = cloned
                        .get("endMs")
                        .and_then(Value::as_f64)
                        .map(|v| v.round().max(0.0) as u64)
                        .or_else(|| existing_win.as_ref().map(|win| win.end_ms))
                        .unwrap_or(s_ms + fallback_dur);
                    let dur_ms = e_ms.saturating_sub(s_ms).max(100);
                    cloned.insert(
                        "anchor".into(),
                        json!({ "mode": "edited_time", "startMs": s_ms }),
                    );
                    cloned.insert("startMs".into(), json!(0));
                    cloned.insert("endMs".into(), json!(dur_ms));
                }
                out.push(Value::Object(cloned));
            }
            "add_audio_clip" | "update_audio_clip" => {
                let mut cloned = obj.clone();
                if let Some(aid) = cloned.remove("assetId") {
                    cloned.entry("libraryId".to_string()).or_insert(aid);
                }
                if let Some(sec) = cloned.remove("syncPointSec").and_then(|v| v.as_f64()) {
                    cloned
                        .entry("syncPointMs".to_string())
                        .or_insert_with(|| json!((sec * 1000.0).round()));
                }
                out.push(Value::Object(cloned));
            }
            "trim_clip_edge" if obj.get("clipStartFlicks").is_none() => {
                validate_allowed_lite_op_keys(
                    "trim_clip_edge",
                    obj,
                    ALLOWED_LITE_TRIM_CLIP_EDGE_KEYS,
                )?;
                let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
                    .map_err(|e| format!("Could not resolve timeline clock for trim: {e}"))?;
                let seg = if let Some(idx) = obj.get("clipIndex").and_then(Value::as_u64) {
                    clock
                        .segments
                        .get(idx as usize)
                        .ok_or_else(|| format!("Unknown clipIndex `{idx}` for trim_clip_edge."))?
                } else {
                    return Err(
                        "`trim_clip_edge` requires `clipIndex` (or `clipStartFlicks`/`clipEndFlicks`)."
                            .into(),
                    );
                };
                if let Some(explicit_sid) = obj
                    .get("sourceId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let seg_sid = seg.source_id.as_uuid().to_string();
                    if explicit_sid != seg_sid {
                        return Err(format!(
                            "`sourceId` `{explicit_sid}` does not match `clipIndex` {} source `{seg_sid}`.",
                            seg.index
                        ));
                    }
                }
                let trim_start = obj
                    .get("trimStart")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let target_source_ms = obj
                    .get("targetSourceMs")
                    .or_else(|| obj.get("targetMs"))
                    .and_then(Value::as_f64)
                    .ok_or("`trim_clip_edge` requires `targetSourceMs`.")?;
                out.push(json!({
                    "op": "trim_clip_edge",
                    "sourceId": seg.source_id.as_uuid().to_string(),
                    "clipStartFlicks": seg.source_start_flicks,
                    "clipEndFlicks": seg.source_end_flicks,
                    "trimStart": trim_start,
                    "targetFlicks": ms_to_flicks(target_source_ms),
                }));
            }
            "add_zoom" | "update_zoom" | "apply_video_effect" | "manage_clip_vfx"
            | "set_clip_vfx" => {
                let mut cloned = obj.clone();
                cloned
                    .entry("clock".to_string())
                    .or_insert_with(|| json!("edited"));
                out.push(Value::Object(cloned));
            }
            "cut_by_words"
            | "cut_by_time"
            | "restore_range"
            | "split_clip"
            | "apply_filter_preset" => {
                let mut cloned = obj.clone();
                if !cloned.contains_key("sourceId")
                    && let Some(ref sid) = first_sid
                {
                    cloned.insert("sourceId".into(), json!(sid));
                }
                out.push(Value::Object(cloned));
            }
            _ => out.push(raw.clone()),
        }
    }
    Ok(out)
}

pub fn call_lite_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "manage_projects" => dispatch_manage_projects(args),
        "transcribe_media" => {
            let action = args["action"].as_str().unwrap_or("status");
            let mut delegated = args.as_object().cloned().unwrap_or_default();
            delegated.remove("projectKey");
            if matches!(action, "list_models" | "download_model") {
                delegated.remove("project");
            } else {
                let pkg = resolve_lite_project_path(args)?;
                delegated.insert("project".into(), json!(pkg.to_string_lossy()));
            }
            delegate_full("transcribe_media", Value::Object(delegated))
        }
        "get_editing_brief" => {
            let pkg = resolve_lite_project_path(args)?;
            let mut delegated = Map::new();
            delegated.insert("project".into(), json!(pkg.to_string_lossy()));
            if let Some(v) = args.get("verbose") {
                delegated.insert("verbose".into(), v.clone());
            }
            if let Some(ms) = args.get("maxSentences").and_then(Value::as_u64) {
                delegated.insert("transcriptLimit".into(), json!(ms.clamp(1, 500)));
            }
            delegate_full("get_editing_brief", Value::Object(delegated))
        }
        "get_transcript" => {
            let pkg = resolve_lite_project_path(args)?;
            let detail = args["detail"].as_str().unwrap_or("sentences");
            if detail == "cuts" {
                let doc = read_committed(&pkg)
                    .map_err(|_| "Could not read saved .ugli project.".to_owned())?;
                let offset = args["offset"].as_u64().unwrap_or(0) as usize;
                let limit = args["limit"].as_u64().unwrap_or(200).clamp(1, 500) as usize;
                let all_cuts: Vec<_> = doc.cuts.all().collect();
                let total = all_cuts.len();
                let rows: Vec<Value> = all_cuts
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(|c| {
                        let start_ms =
                            (c.range.start().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64 * 100.0)
                                .round()
                                / 100.0;
                        let end_ms = (c.range.end().0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64
                            * 100.0)
                            .round()
                            / 100.0;
                        let dur_ms = ((end_ms - start_ms).max(0.0) * 100.0).round() / 100.0;
                        json!({
                            "id": c.id.as_uuid().to_string(),
                            "sourceId": c.source_id.as_uuid().to_string(),
                            "startMs": start_ms,
                            "endMs": end_ms,
                            "durationMs": dur_ms,
                            "status": c.status,
                            "reason": c.reason,
                            "origin": c.origin,
                            "locked": c.locked,
                            "note": c.note,
                        })
                    })
                    .collect();
                return wrap_json_payload(json!({
                    "project": fence_untrusted_text(&doc.project.name),
                    "unit": "ms",
                    "rows": rows,
                    "total": total,
                    "offset": offset,
                }));
            }
            let mut d = Map::new();
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            d.insert("detail".into(), json!(detail));
            d.insert("compact".into(), json!(true));
            for k in ["keptOnly", "onlyFillers", "matchWords", "offset", "limit"] {
                if let Some(v) = args.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            delegate_full("get_cut_transcript", Value::Object(d))
        }
        "inspect_visuals" => {
            let mode = args["mode"]
                .as_str()
                .ok_or("Missing `mode` for inspect_visuals.")?;
            let pkg = resolve_lite_project_path(args)?;
            let pkg_str = pkg.to_string_lossy().into_owned();
            match mode {
                "graphic_frames" | "inspect_composition" | "caption_layout" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    d.insert("mode".into(), json!(mode));
                    for k in [
                        "graphicId",
                        "placementId",
                        "timeMs",
                        "targetPlatform",
                        "includeBase64",
                    ] {
                        if let Some(v) = args.get(k) {
                            d.insert(k.into(), v.clone());
                        }
                    }
                    delegate_full("inspect_graphic_visuals", Value::Object(d))
                }
                "change_keyframes" | "storyboard" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if mode == "change_keyframes" {
                        d.insert("mode".into(), json!("change_keyframes"));
                    }
                    for k in ["focusRangeMs", "includeBase64"] {
                        if let Some(v) = args.get(k) {
                            d.insert(k.into(), v.clone());
                        }
                    }
                    delegate_full("get_storyboard", Value::Object(d))
                }
                "frame" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if let Some(t) = args.get("timeMs") {
                        d.insert("timeMs".into(), t.clone());
                    }
                    if let Some(b) = args.get("includeBase64") {
                        d.insert("includeBase64".into(), b.clone());
                    }
                    delegate_full("get_clip_frame", Value::Object(d))
                }
                "subject_framing" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if let Some(sid) = args.get("sourceId") {
                        d.insert("sourceId".into(), sid.clone());
                    }
                    if let Some(refresh) = args.get("refresh") {
                        d.insert("refresh".into(), refresh.clone());
                    }
                    delegate_full("get_subject_framing", Value::Object(d))
                }
                "speech_energy" => {
                    delegate_full("get_speech_energy", json!({ "project": pkg_str }))
                }
                "audio_beats" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if let Some(aid) = args.get("assetId") {
                        d.insert("libraryId".into(), aid.clone());
                    }
                    delegate_full("get_audio_beats", Value::Object(d))
                }
                "audio_analysis" => {
                    delegate_full("verify_audio_mix", json!({ "project": pkg_str }))
                }
                "silences" => delegate_full("get_silences", json!({ "project": pkg_str })),
                "best_cover" => {
                    delegate_full("find_best_cover_frame", json!({ "project": pkg_str }))
                }
                other => Err(format!("Unsupported inspect_visuals mode `{other}`.")),
            }
        }
        "get_catalog" => {
            let mut d = Map::new();
            for k in [
                "domain",
                "query",
                "category",
                "assetId",
                "templateId",
                "limit",
            ] {
                if let Some(v) = args.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            delegate_full("search_creative_catalog", Value::Object(d))
        }
        "apply_project_edits" => {
            let pkg = resolve_lite_project_path(args)?;
            let doc = read_committed(&pkg)
                .map_err(|e| format!("Could not read saved .ugli project: {e}"))?;
            let raw_ops = args["operations"]
                .as_array()
                .ok_or("`operations` must be a non-empty array.")?;
            let normalized_ops = normalize_lite_operations(&doc, raw_ops)?;
            let mut d = Map::new();
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            d.insert("operations".into(), Value::Array(normalized_ops));
            for k in ["expectedRevision", "idempotencyKey", "label", "dryRun"] {
                if let Some(v) = args.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            let full_resp = delegate_full("apply_project_edits", Value::Object(d))?;
            let parsed = parse_tool_text_json(&full_resp)?;
            let after_doc = read_committed(&pkg).unwrap_or(doc);
            let rendered_ms = RenderedTimelineClock::build(&after_doc.project, &after_doc.cuts)
                .map(|c| c.rendered_duration_ms.round() as u64)
                .unwrap_or(0);
            // Compact delta receipt (~40 tokens, `20-clean-slate-audit-and-token-economics.md` §4.1)
            wrap_json_payload(json!({
                "revision": parsed["revision"],
                "applied": parsed["applied"],
                "mutated": parsed["mutated"],
                "dryRun": parsed["dryRun"],
                "deduplicated": parsed.get("deduplicated").cloned().unwrap_or(json!(false)),
                "renderedDurationMs": rendered_ms,
                "changeSummary": parsed["changeSummary"],
                "created": parsed["created"],
                "warnings": parsed["warnings"],
            }))
        }
        "patch_element" => dispatch_lite_patch_element(args),
        "captions_and_translate" => {
            let pkg = resolve_lite_project_path(args)?;
            let action = args["action"]
                .as_str()
                .ok_or("Missing `action` for captions_and_translate.")?;
            let mut d = Map::new();
            if let Some(p) = args.get("params").and_then(Value::as_object) {
                for (k, v) in p {
                    d.insert(k.clone(), v.clone());
                }
            }
            if let Some(obj) = args.as_object() {
                for (k, v) in obj {
                    if !matches!(k.as_str(), "action" | "params" | "subtitlePath") {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
            d.remove("projectKey");
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            if let Some(sp) = args.get("subtitlePath") {
                d.entry("path".to_string()).or_insert_with(|| sp.clone());
            }
            let target = match action {
                "get" => "fc_captions_get",
                "edit" => "fc_captions_edit",
                "translate" => "fc_captions_translate",
                "import_subtitles" => "import_subtitles",
                "correct_transcript" => "fc_transcript_correct",
                "glossary_add" => "fc_glossary_add",
                "glossary_get" => "fc_glossary_get",
                other => {
                    return Err(format!(
                        "Unsupported captions_and_translate action `{other}`."
                    ));
                }
            };
            if matches!(action, "get" | "edit" | "translate" | "correct_transcript") {
                let doc = read_committed(&pkg)
                    .map_err(|e| format!("Could not read saved .ugli project: {e}"))?;
                if let Some(sid) = d.remove("sourceId") {
                    d.entry("take".to_string()).or_insert(sid);
                }
                if !d.contains_key("take")
                    && let Some(src) = doc
                        .project
                        .sources()
                        .iter()
                        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
                        .or_else(|| doc.project.sources().first())
                {
                    d.insert("take".into(), json!(src.id.as_uuid().to_string()));
                }
                if matches!(action, "get" | "edit" | "translate") {
                    if let Some(lang_val) = d.remove("language") {
                        d.entry("lang".to_string()).or_insert(lang_val);
                    }
                    if matches!(action, "get" | "edit") && !d.contains_key("lang") {
                        let default_lang = if doc.captions.language.trim().is_empty() {
                            "en"
                        } else {
                            doc.captions.language.as_str()
                        };
                        d.insert("lang".into(), json!(default_lang));
                    }
                } else {
                    d.remove("language");
                }
                if action == "edit" {
                    if !d.contains_key("ops")
                        && let Some(raw_lines) = d.remove("lines")
                    {
                        d.insert("ops".into(), raw_lines);
                    } else {
                        d.remove("lines");
                    }
                    if let Some(ops_arr) = d.get_mut("ops").and_then(Value::as_array_mut) {
                        for item in ops_arr {
                            if let Some(item_obj) = item.as_object_mut() {
                                if !item_obj.contains_key("text")
                                    && let Some(arr) =
                                        item_obj.remove("lines").and_then(|v| v.as_array().cloned())
                                {
                                    let joined = arr
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    item_obj.insert("text".into(), json!(joined));
                                }
                                if !item_obj.contains_key("kind") && item_obj.contains_key("text") {
                                    item_obj.insert("kind".into(), json!("text"));
                                }
                            }
                        }
                    }
                } else if action == "translate" {
                    if !d.contains_key("lines")
                        && let Some(raw_ops) = d.remove("ops")
                    {
                        d.insert("lines".into(), raw_ops);
                    } else {
                        d.remove("ops");
                    }
                    if let Some(lines_arr) = d.get_mut("lines").and_then(Value::as_array_mut) {
                        for item in lines_arr {
                            if let Some(item_obj) = item.as_object_mut() {
                                if item_obj.get("kind").and_then(Value::as_str) == Some("text") {
                                    item_obj.remove("kind");
                                }
                                if !item_obj.contains_key("text")
                                    && let Some(arr) =
                                        item_obj.remove("lines").and_then(|v| v.as_array().cloned())
                                {
                                    let joined = arr
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    item_obj.insert("text".into(), json!(joined));
                                }
                            }
                        }
                    }
                } else {
                    d.remove("ops");
                    d.remove("lines");
                }
                if action != "correct_transcript" {
                    d.remove("corrections");
                }
                d.remove("term");
                // Strip Lite-only wrapper keys that `fc_*` rejects under `additionalProperties: false`.
                for wrapper_key in ["format", "content"] {
                    d.remove(wrapper_key);
                }
            } else if matches!(action, "glossary_get" | "glossary_add") {
                d.entry("scope".to_string())
                    .or_insert_with(|| json!("project"));
                if action == "glossary_get" {
                    d.remove("term");
                }
                for wrapper_key in [
                    "language",
                    "format",
                    "content",
                    "ops",
                    "lines",
                    "corrections",
                ] {
                    d.remove(wrapper_key);
                }
            } else if action == "import_subtitles" {
                for wrapper_key in ["ops", "lines", "corrections", "term"] {
                    d.remove(wrapper_key);
                }
            }
            delegate_full(target, Value::Object(d))
        }
        "video_template" => {
            let action = args["action"]
                .as_str()
                .ok_or("Missing `action` for video_template.")?;
            let mut d = Map::new();
            if let Some(p) = args.get("params").and_then(Value::as_object) {
                for (k, v) in p {
                    d.insert(k.clone(), v.clone());
                }
            }
            for k in ["templateId", "planId", "expectedRevision"] {
                if let Some(v) = args.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            if !matches!(action, "list" | "get") {
                let pkg = resolve_lite_project_path(args)?;
                d.insert("project".into(), json!(pkg.to_string_lossy()));
            } else if let Ok(pkg) = resolve_lite_project_path(args) {
                d.insert("project".into(), json!(pkg.to_string_lossy()));
            }
            let target = match action {
                "list" => "list_video_templates",
                "get" => "get_video_template",
                "plan" => "plan_video_template",
                "preview" => "render_template_preview",
                "apply" => "apply_video_template",
                "revise" => "revise_video_template",
                "compose" => "compose_video_templates",
                "swap_block" => "swap_template_block",
                "remove_block" => "remove_template_block",
                other => return Err(format!("Unsupported video_template action `{other}`.")),
            };
            delegate_full(target, Value::Object(d))
        }
        "undo_redo" => {
            let pkg = resolve_lite_project_path(args)?;
            let action = args["action"]
                .as_str()
                .ok_or("Missing `action` for undo_redo.")?;
            let pkg_str = pkg.to_string_lossy().into_owned();
            match action {
                "undo" | "redo" => {
                    let steps = if let Some(explicit_steps) =
                        args.get("steps").and_then(Value::as_u64)
                    {
                        explicit_steps.clamp(1, 32)
                    } else if let Some(target_rev) =
                        args.get("targetRevision").and_then(Value::as_u64)
                    {
                        let doc = read_committed(&pkg)
                            .map_err(|e| format!("Could not read saved .ugli project: {e}"))?;
                        if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
                            && expected != doc.captions.agent_revision
                        {
                            return Err(serde_json::to_string(&tools::ToolError::stale(format!(
                                "Project is at revision {}, not expected revision {expected}.",
                                doc.captions.agent_revision
                            )))
                            .unwrap_or_else(|_| {
                                format!(
                                    "Project is at revision {}, not expected revision {expected}.",
                                    doc.captions.agent_revision
                                )
                            }));
                        }
                        let computed = crate::tools::context::steps_to_target_revision(
                            &doc, action, target_rev,
                        )?;
                        if computed == 0 {
                            let state = undo_redo_state(&doc);
                            return wrap_json_payload(json!({
                                "revision": doc.captions.agent_revision,
                                "action": action,
                                "mutated": false,
                                "restoredRevision": target_rev,
                                "canUndo": state.can_undo,
                                "canRedo": state.can_redo,
                                "undoLabel": state.undo_label,
                                "redoLabel": state.redo_label,
                            }));
                        }
                        if computed > 32 {
                            return Err(format!(
                                "Target revision {target_rev} is {computed} steps away (maximum single `undo_redo` jump is 32 steps)."
                            ));
                        }
                        computed
                    } else {
                        1
                    };
                    let mut last_resp = None;
                    for step in 0..steps {
                        let mut d = Map::new();
                        d.insert("project".into(), json!(pkg_str));
                        if step == 0
                            && let Some(er) = args.get("expectedRevision")
                        {
                            d.insert("expectedRevision".into(), er.clone());
                        }
                        last_resp = Some(delegate_full(action, Value::Object(d))?);
                    }
                    last_resp.ok_or_else(|| "No undo/redo step executed.".into())
                }
                "diff" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if let Some(v) = args
                        .get("fromRevision")
                        .or_else(|| args.get("targetRevision"))
                    {
                        d.insert("fromRevision".into(), v.clone());
                    }
                    if let Some(v) = args.get("toRevision") {
                        d.insert("toRevision".into(), v.clone());
                    }
                    delegate_full("diff_revisions", Value::Object(d))
                }
                "revert_domain" => {
                    let mut d = Map::new();
                    d.insert("project".into(), json!(pkg_str));
                    if let Some(tr) = args
                        .get("targetRevision")
                        .or_else(|| args.get("toRevision"))
                        .or_else(|| args.get("fromRevision"))
                    {
                        d.insert("targetRevision".into(), tr.clone());
                    }
                    if let Some(doms) = args.get("domains") {
                        d.insert("domains".into(), doms.clone());
                    }
                    if let Some(er) = args.get("expectedRevision") {
                        d.insert("expectedRevision".into(), er.clone());
                    }
                    delegate_full("revert_domain", Value::Object(d))
                }
                other => Err(format!("Unsupported undo_redo action `{other}`.")),
            }
        }
        "run_qa_and_physics" => {
            let pkg = resolve_lite_project_path(args)?;
            let mut d = Map::new();
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            let platform = args["targetPlatform"].as_str().unwrap_or("universal");
            d.insert("targetPlatform".into(), json!(platform));
            for k in ["checkGraphics", "autoRepair", "runPhysics"] {
                if let Some(v) = args.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            delegate_full("run_qa_and_physics", Value::Object(d))
        }
        "export_media" => dispatch_lite_export_media(args),
        "manage_motion_graphics" | "render_graphics_job" => {
            let pkg = resolve_lite_project_path(args)?;
            let mut d = args.as_object().cloned().unwrap_or_default();
            d.remove("projectKey");
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            delegate_full(name, Value::Object(d))
        }
        other => Err(format!("Unknown Ugli Core tool `{other}`.")),
    }
}

fn dispatch_manage_projects(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .ok_or("Missing `action` for manage_projects.")?;
    match action {
        "create" => {
            let first_media = args["mediaPaths"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str);
            let pkg_path = if let Some(explicit) = args["project"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                PathBuf::from(explicit)
            } else {
                default_new_lite_project_path(args["name"].as_str(), first_media)?
            };
            let pkg_str = pkg_path.to_string_lossy().into_owned();
            let create_resp = create_project_from_media_mcp(&json!({
                "project": pkg_str,
                "mediaPaths": args["mediaPaths"],
                "name": args["name"],
                "canvas": "Vertical9x16"
            }))?;
            let mut payload = parse_tool_text_json(&create_resp)?;
            let doc = read_committed(&pkg_path)
                .map_err(|_| "Could not read newly created .ugli project.".to_owned())?;
            let project_key = register_session_project_key(&pkg_path);
            let _ = set_lite_active_project(Some(&pkg_path), Some(&doc.project.name));

            let mut transcription_job_id = Value::Null;
            let mut transcription_error: Option<String> = None;
            if args["autoTranscribe"].as_bool().unwrap_or(false) {
                let engine = args["speechEngine"].as_str().unwrap_or("auto");
                match delegate_full(
                    "transcribe_media",
                    json!({
                        "project": pkg_str,
                        "action": "start",
                        "engine": engine
                    }),
                ) {
                    Ok(tx_resp) => {
                        if let Ok(tx_json) = parse_tool_text_json(&tx_resp)
                            && let Some(jid) = tx_json.get("jobId")
                        {
                            transcription_job_id = jid.clone();
                        }
                    }
                    Err(err_msg) => {
                        transcription_error = Some(err_msg);
                    }
                }
            }
            let normalized_sources: Vec<Value> = doc
                .project
                .sources()
                .iter()
                .map(|s| {
                    json!({
                        "id": s.id.as_uuid().to_string(),
                        "durMs": (s.duration.0.max(0) * 1000) / FLICKS_PER_SECOND,
                        "w": s.display_width,
                        "h": s.display_height,
                        "hasAudio": s.has_audio,
                    })
                })
                .collect();
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("serverVersion".into(), json!(crate::release_version()));
                obj.insert(
                    "projectPath".into(),
                    json!(normalize_display_path(&pkg_path)),
                );
                obj.insert("projectKey".into(), json!(project_key));
                obj.insert(
                    "name".into(),
                    json!(fence_untrusted_text(&doc.project.name)),
                );
                obj.insert("canvas".into(), json!("Vertical9x16"));
                obj.insert("revision".into(), json!(doc.captions.agent_revision));
                obj.insert("sources".into(), json!(normalized_sources));
                obj.insert("transcriptionJobId".into(), transcription_job_id);
                if let Some(ref err_msg) = transcription_error {
                    obj.insert("transcriptionError".into(), json!(err_msg));
                    obj.insert("warnings".into(), json!([err_msg]));
                }
            }
            wrap_json_payload(payload)
        }
        "open" => {
            let raw = args["project"]
                .as_str()
                .or_else(|| args["path"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Provide `project` (.ugli path or `prj_...` key) for `manage_projects(action: \"open\")`.")?;
            let pkg = if is_valid_project_key(raw) {
                let pb = lookup_session_project_key(raw).ok_or_else(|| {
                    "Unknown or expired editor project handle (`projectKey`). Pass the `.ugli` path."
                        .to_owned()
                })?;
                let sandbox = SandboxPolicy::from_env_or_os(false);
                sandbox
                    .validate_project_package_path(&pb.to_string_lossy())
                    .map_err(|e| e.to_string())?;
                pb
            } else {
                let sandbox = SandboxPolicy::from_env_or_os(false);
                sandbox
                    .validate_project_package_path(raw)
                    .map_err(|e| e.to_string())?;
                PathBuf::from(raw)
            };
            let doc = read_committed(&pkg)
                .map_err(|_| format!("Could not open .ugli project at `{raw}`."))?;
            let project_key = register_session_project_key(&pkg);
            set_lite_active_project(Some(&pkg), Some(&doc.project.name))
                .map_err(|e| e.to_string())?;
            let sources: Vec<Value> = doc
                .project
                .sources()
                .iter()
                .map(|s| {
                    json!({
                        "id": s.id.as_uuid().to_string(),
                        "durMs": (s.duration.0.max(0) * 1000) / FLICKS_PER_SECOND,
                        "w": s.display_width,
                        "h": s.display_height,
                        "hasAudio": s.has_audio,
                    })
                })
                .collect();
            wrap_json_payload(json!({
                "serverVersion": crate::release_version(),
                "projectPath": normalize_display_path(&pkg),
                "projectKey": project_key,
                "name": fence_untrusted_text(&doc.project.name),
                "canvas": format!("{:?}", doc.project.canvas),
                "revision": doc.captions.agent_revision,
                "sources": sources,
            }))
        }
        "active" => {
            if let Ok(pkg) = resolve_lite_project_path(args)
                && let Ok(doc) = read_committed(&pkg)
            {
                return wrap_json_payload(json!({
                    "serverVersion": crate::release_version(),
                    "hasActiveProject": true,
                    "projectPath": normalize_display_path(&pkg),
                    "name": fence_untrusted_text(&doc.project.name),
                    "canvas": format!("{:?}", doc.project.canvas),
                    "revision": doc.captions.agent_revision,
                    "sourceCount": doc.project.sources().len(),
                }));
            }
            wrap_json_payload(json!({
                "serverVersion": crate::release_version(),
                "hasActiveProject": false
            }))
        }
        "list" => {
            let mut d = Map::new();
            if let Some(dir) = args["directory"].as_str().filter(|s| !s.trim().is_empty()) {
                d.insert("directory".into(), json!(dir));
            } else if let Some(os_paths) = OsPaths::resolve()
                && os_paths.projects_dir.is_dir()
            {
                d.insert(
                    "directory".into(),
                    json!(os_paths.projects_dir.to_string_lossy()),
                );
            }
            delegate_full("list_projects", Value::Object(d))
        }
        "import_media" => {
            let pkg = resolve_lite_project_path(args)?;
            let media_path = args["path"]
                .as_str()
                .or_else(|| {
                    args["mediaPaths"]
                        .as_array()
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Provide `path` (or `mediaPaths[0]`) for `import_media`.")?;
            let role = args["role"].as_str().unwrap_or("primary");
            delegate_full(
                "import_media",
                json!({
                    "project": pkg.to_string_lossy(),
                    "path": media_path,
                    "role": role
                }),
            )
        }
        "relink" => {
            let pkg = resolve_lite_project_path(args)?;
            let sid_raw = args["sourceId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Provide `sourceId` for `relink`.")?;
            let new_path_raw = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Provide new `path` for `relink`.")?;
            let sandbox = SandboxPolicy::from_env_or_os(false);
            let safe_path = sandbox
                .validate_read_path(new_path_raw)
                .map_err(|e| e.to_string())?;
            let sid_uuid =
                Uuid::parse_str(sid_raw).map_err(|_| format!("Invalid sourceId `{sid_raw}`."))?;
            let sid = SourceId::try_from(sid_uuid)
                .map_err(|_| format!("Invalid sourceId `{sid_raw}`."))?;
            let resources_dir = discover_mcp_resources_dir();
            let dev_override = std::env::var("UGLI_MEDIA_BIN_DIR").ok().map(PathBuf::from);
            let media_tools =
                MediaTools::locate(Path::new(&resources_dir), dev_override.as_deref()).map_err(
                    |_| "The bundled media tools (ffprobe) are unavailable for relink.".to_owned(),
                )?;
            let probed = media_tools
                .probe(&safe_path, 0)
                .map_err(|e| format!("Could not probe replacement media: {e}"))?;
            let probed_source = probed.source;
            let payload = agent_transaction(&pkg, |doc| {
                let existing = doc
                    .project
                    .sources()
                    .iter()
                    .find(|s| s.id == sid)
                    .cloned()
                    .ok_or_else(|| "Unknown sourceId.".to_owned())?;
                let mut replacement = probed_source;
                if replacement.duration != existing.duration
                    || replacement.frame_rate != existing.frame_rate
                {
                    return Err(
                        "Replacement media duration or frame rate does not match original source."
                            .into(),
                    );
                }
                replacement.id = existing.id;
                replacement.order = existing.order;
                replacement.variable_frame_rate = existing.variable_frame_rate;
                doc.project
                    .relink_source(&existing, replacement)
                    .map_err(|e| {
                        format!("Source dimensions or duration do not match for relink: {e}")
                    })?;
                Ok(json!({
                    "relinked": true,
                    "sourceId": sid_raw,
                    "path": normalize_display_path(&safe_path),
                    "revision": doc.captions.agent_revision + 1,
                }))
            })?;
            wrap_json_payload(payload)
        }
        other => Err(format!("Unsupported manage_projects action `{other}`.")),
    }
}

fn dispatch_lite_patch_element(args: &Value) -> Result<Value, String> {
    let pkg = resolve_lite_project_path(args)?;
    let target = args["target"]
        .as_str()
        .ok_or("Missing `target` for patch_element.")?;
    let action = args["action"].as_str().unwrap_or("update");
    let delete = action == "delete";
    let pkg_str = pkg.to_string_lossy().into_owned();
    let mut patch = args
        .get("patch")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    match target {
        "motion_graphic" | "graphic_clip" => {
            patch.insert("project".into(), json!(pkg_str));
            if let Some(er) = args.get("expectedRevision") {
                patch.insert("expectedRevision".into(), er.clone());
            }
            if delete {
                patch.insert("action".into(), json!("delete"));
                if let Some(id) = args.get("id") {
                    patch
                        .entry("graphicId".to_string())
                        .or_insert_with(|| id.clone());
                }
            } else if action == "replace" {
                patch.insert("action".into(), json!("replace"));
                if let Some(id) = args.get("id") {
                    patch
                        .entry("placementId".to_string())
                        .or_insert_with(|| id.clone());
                }
            } else if !patch.contains_key("action") {
                let inferred = if patch.contains_key("parameters") {
                    "update_parameters"
                } else if patch.contains_key("files") {
                    "update_source"
                } else {
                    "update_placement"
                };
                patch.insert("action".into(), json!(inferred));
                if let Some(id) = args.get("id") {
                    if inferred == "update_placement" {
                        patch
                            .entry("placementId".to_string())
                            .or_insert_with(|| id.clone());
                    } else {
                        patch
                            .entry("graphicId".to_string())
                            .or_insert_with(|| id.clone());
                    }
                }
            }
            if patch.get("action").and_then(Value::as_str) == Some("update_placement")
                && !patch.contains_key("placement")
            {
                let mut placement = Map::new();
                for key in [
                    "xNorm",
                    "yNorm",
                    "clock",
                    "startMs",
                    "endMs",
                    "durationMs",
                    "scale",
                    "rotationDeg",
                    "opacity",
                    "zIndex",
                    "behindSubject",
                    "anchor",
                    "sourceInMs",
                    "sourceOutMs",
                    "sfxPresetId",
                ] {
                    if let Some(v) = patch.remove(key) {
                        placement.insert(key.to_string(), v);
                    }
                }
                if !placement.is_empty() {
                    patch.insert("placement".into(), Value::Object(placement));
                }
            }
            delegate_full("manage_motion_graphics", Value::Object(patch))
        }
        "timed_text" => {
            let raw_id = args["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing `id` for timed_text patch.")?;
            let resolved_id = if let Ok(u) = Uuid::parse_str(raw_id) {
                u.to_string()
            } else {
                let h = blake3::hash(format!("ugli_lite_timed_text:{raw_id}").as_bytes());
                let mut b = [0u8; 16];
                b.copy_from_slice(&h.as_bytes()[..16]);
                b[6] = (b[6] & 0x0F) | 0x40;
                b[8] = (b[8] & 0x3F) | 0x80;
                Uuid::from_bytes(b).to_string()
            };
            if delete {
                let mut d = json!({
                    "project": pkg_str,
                    "id": resolved_id,
                });
                if let Some(er) = args.get("expectedRevision") {
                    d["expectedRevision"] = er.clone();
                }
                delegate_full("delete_timed_text", d)
            } else {
                patch.insert("op".into(), json!("upsert_timed_text"));
                patch.insert("id".into(), json!(resolved_id));
                let mut batch_args = json!({
                    "project": pkg_str,
                    "operations": [Value::Object(patch)]
                });
                if let Some(er) = args.get("expectedRevision") {
                    batch_args["expectedRevision"] = er.clone();
                }
                call_lite_tool("apply_project_edits", &batch_args)
            }
        }
        "caption_style" => {
            patch.insert("op".into(), json!("set_caption_style"));
            let mut batch_args = json!({
                "project": pkg_str,
                "operations": [Value::Object(patch)]
            });
            if let Some(er) = args.get("expectedRevision") {
                batch_args["expectedRevision"] = er.clone();
            }
            call_lite_tool("apply_project_edits", &batch_args)
        }
        "video_clip" => {
            patch.insert("project".into(), json!(pkg_str));
            if let Some(er) = args.get("expectedRevision") {
                patch.insert("expectedRevision".into(), er.clone());
            }
            if let Some(id) = args.get("id") {
                patch
                    .entry("sourceId".to_string())
                    .or_insert_with(|| id.clone());
            }
            if delete {
                delegate_full("reset_clip_transform", Value::Object(patch))
            } else if patch.contains_key("rate") {
                delegate_full("set_clip_speed", Value::Object(patch))
            } else {
                delegate_full("set_clip_transform", Value::Object(patch))
            }
        }
        "cut" => {
            let cid = args["id"].as_str().ok_or("Missing `id` for cut patch.")?;
            let mut ops: Vec<Value> = Vec::new();
            if delete {
                ops.push(json!({ "op": "set_cut_status", "cutId": cid, "status": "Undone" }));
            } else {
                let has_trim = patch.contains_key("startMs") || patch.contains_key("endMs");
                if has_trim {
                    let mut trim_op = Map::new();
                    trim_op.insert("op".into(), json!("trim_cut"));
                    trim_op.insert("cutId".into(), json!(cid));
                    if let Some(s) = patch.get("startMs") {
                        trim_op.insert("startMs".into(), s.clone());
                    }
                    if let Some(e) = patch.get("endMs") {
                        trim_op.insert("endMs".into(), e.clone());
                    }
                    ops.push(Value::Object(trim_op));
                }
                if let Some(st) = patch.get("status") {
                    ops.push(json!({ "op": "set_cut_status", "cutId": cid, "status": st }));
                } else if !has_trim {
                    ops.push(json!({ "op": "set_cut_status", "cutId": cid, "status": "Approved" }));
                }
            }
            let mut batch = json!({
                "project": pkg_str,
                "operations": ops
            });
            if let Some(er) = args.get("expectedRevision") {
                batch["expectedRevision"] = er.clone();
            }
            delegate_full("apply_project_edits", batch)
        }
        _ => {
            if target == "zoom" && !delete {
                patch
                    .entry("clock".to_string())
                    .or_insert_with(|| json!("edited"));
            }
            let mut delegated = json!({
                "project": pkg_str,
                "kind": target,
                "id": args.get("id").cloned().unwrap_or(Value::Null),
                "delete": delete,
                "patch": Value::Object(patch)
            });
            if let Some(er) = args.get("expectedRevision") {
                delegated["expectedRevision"] = er.clone();
            }
            super::compact::call_compact_tool("patch_element", &delegated)
        }
    }
}

fn dispatch_lite_export_media(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .ok_or("Missing `action` for export_media.")?;
    match action {
        "quick_preview" => {
            let pkg = resolve_lite_project_path(args)?;
            let requested_dest = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let validated_dest = if let Some(dest_raw) = requested_dest {
                let doc = read_committed(&pkg)
                    .map_err(|_| "Could not read saved .ugli project.".to_owned())?;
                let source_paths: Vec<PathBuf> = doc
                    .project
                    .sources()
                    .iter()
                    .map(|s| s.path.clone())
                    .collect();
                let sandbox = SandboxPolicy::from_env_or_os(false);
                Some(
                    sandbox
                        .validate_preview_output_path(dest_raw, &source_paths)
                        .map_err(|e| e.to_string())?,
                )
            } else {
                None
            };
            let mut d = Map::new();
            d.insert("project".into(), json!(pkg.to_string_lossy()));
            let dest_ext = validated_dest
                .as_ref()
                .and_then(|p| p.extension().and_then(|e| e.to_str()))
                .map(|e| e.to_ascii_lowercase());
            if let Some(fmt_raw) = args.get("format").and_then(Value::as_str) {
                let fmt_norm = fmt_raw.trim().to_ascii_lowercase();
                if let Some(ref ext) = dest_ext
                    && !fmt_norm.is_empty()
                    && &fmt_norm != ext
                {
                    return Err(format!(
                        "Quick preview `format` (`{fmt_norm}`) does not match `path` extension (`.{ext}`)."
                    ));
                }
                d.insert("format".into(), json!(fmt_norm));
            } else if let Some(ref ext) = dest_ext {
                d.insert("format".into(), json!(ext));
            }
            let resp = delegate_full("render_quick_preview", Value::Object(d))?;
            let Some(dest_path) = validated_dest else {
                return Ok(resp);
            };
            let mut parsed = parse_tool_text_json(&resp)?;
            let cache_path_str = parsed["path"]
                .as_str()
                .ok_or_else(|| "Quick preview completed without an output file path.".to_owned())?
                .to_owned();
            let cache_path = PathBuf::from(&cache_path_str);
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "Could not create quick_preview output directory `{}`: {e}",
                        parent.display()
                    )
                })?;
            }
            let tmp_dest = dest_path.with_extension(format!(
                "{}.tmp.{}",
                dest_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("mp4"),
                Uuid::now_v7().simple()
            ));
            fs::copy(&cache_path, &tmp_dest)
                .map_err(|e| format!("Could not copy quick_preview to requested path: {e}"))?;
            if let Ok(meta) = fs::symlink_metadata(&dest_path)
                && (meta.file_type().is_symlink() || meta.is_dir())
            {
                let _ = fs::remove_file(&tmp_dest);
                return Err(format!(
                    "Refusing to overwrite symlink or directory at `{}`.",
                    dest_path.display()
                ));
            }
            if let Err(e) = fs::rename(&tmp_dest, &dest_path) {
                let _ = fs::remove_file(&tmp_dest);
                return Err(format!("Could not finalize quick_preview output path: {e}"));
            }
            if let Some(obj) = parsed.as_object_mut() {
                obj.insert(
                    "cachePath".into(),
                    json!(normalize_display_path(&cache_path)),
                );
                obj.insert("path".into(), json!(normalize_display_path(&dest_path)));
            }
            wrap_json_payload(parsed)
        }
        "prepare_movie" => {
            let pkg = resolve_lite_project_path(args)?;
            delegate_full(
                "prepare_movie_export",
                json!({ "project": pkg.to_string_lossy() }),
            )
        }
        "start_movie" => {
            let pkg = resolve_lite_project_path(args)?;
            let out_path = args["path"]
                .as_str()
                .ok_or("Provide output `.mp4` `path` for `start_movie`.")?;
            let confirm = args["confirmExport"].as_bool().unwrap_or(false);
            if !confirm {
                return Err("Deliverable export requires explicit `confirmExport: true`.".into());
            }
            let expected_rev = match args.get("expectedRevision").and_then(Value::as_u64) {
                Some(rev) => rev,
                None => {
                    read_committed(&pkg)
                        .map_err(|_| "Could not read saved .ugli project.".to_owned())?
                        .captions
                        .agent_revision
                }
            };
            let resolution = match args["resolution"].as_str().unwrap_or("vertical1080") {
                "vertical720" | "720p" => "vertical720",
                _ => "vertical1080",
            };
            let mut d = json!({
                "project": pkg.to_string_lossy(),
                "path": out_path,
                "resolution": resolution,
                "expectedRevision": expected_rev,
                "confirmExport": true
            });
            if let Some(fps) = args.get("fps") {
                d["fps"] = fps.clone();
            }
            if let Some(fmt) = args.get("format") {
                d["format"] = fmt.clone();
            }
            delegate_full("start_movie_export", d)
        }
        "movie_status" => {
            let pkg = resolve_lite_project_path(args)?;
            delegate_full(
                "get_movie_export",
                json!({
                    "project": pkg.to_string_lossy(),
                    "jobId": args["jobId"]
                }),
            )
        }
        "cancel_movie" => {
            let pkg = resolve_lite_project_path(args)?;
            delegate_full(
                "cancel_movie_export",
                json!({
                    "project": pkg.to_string_lossy(),
                    "jobId": args["jobId"]
                }),
            )
        }
        "cover_frame" => {
            let pkg = resolve_lite_project_path(args)?;
            delegate_full(
                "export_cover_frame",
                json!({
                    "project": pkg.to_string_lossy(),
                    "timeMs": args["timeMs"].as_f64().unwrap_or(0.0),
                    "outputPath": args["path"],
                    "confirmExport": args["confirmExport"].as_bool().unwrap_or(false)
                }),
            )
        }
        "subtitles" => {
            let pkg = resolve_lite_project_path(args)?;
            delegate_full(
                "export_subtitles",
                json!({
                    "project": pkg.to_string_lossy(),
                    "outputPath": args["path"],
                    "format": args["format"].as_str().unwrap_or("srt"),
                    "confirmExport": args["confirmExport"].as_bool().unwrap_or(false)
                }),
            )
        }
        "verify_file" => {
            let pkg = resolve_lite_project_path(args)?;
            let fp = args["path"]
                .as_str()
                .ok_or("Provide `path` to rendered MP4 for `verify_file`.")?;
            delegate_full(
                "verify_export_file",
                json!({
                    "project": pkg.to_string_lossy(),
                    "filePath": fp
                }),
            )
        }
        other => Err(format!("Unsupported export_media action `{other}`.")),
    }
}
