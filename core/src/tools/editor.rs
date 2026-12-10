//! Full-editor Ugli tool surface (`AGT-02`) shared by Ugli's in-app Agent and `ugli-mcp`.
//!
//! Uses clean Ugli naming (no `fc_*` prefix on new tools) and routes mutating edits
//! through `batch::execute` so every tool shares atomic validation, revision checking,
//! rollback-on-failure, and labeled single-step Undo/Redo.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec, batch, project_summary};
use crate::{
    audio::{cache::ProjectCache, silence::SilenceMap},
    captions,
    cutlist::kept::kept_ranges,
    media::screen_index::ScreenEventIndex,
    model::cut::CutStatus,
    project::Document,
    rules,
    time::{FLICKS_PER_SECOND, Time},
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

fn flicks_to_ms(flicks: i64) -> i64 {
    (flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round() as i64
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        // --- Discovery ---
        ToolSpec {
            name: "list_projects".into(),
            description: "Discover saved Ugli project packages (.ugli / .roughcut) in a directory (defaults to ~/Movies/Ugli or current project parent).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "directory": {"type": "string", "description": "Optional absolute directory path to scan for .ugli packages."}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "get_active_project".into(),
            description: "Return identity, package path (when known), revision, canvas, and edited duration for the active Ugli project.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "get_project_state".into(),
            description: "Read full structured project state: sources, kept clips, cuts, recording layouts, timed text overlays, clip animations, and caption settings.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        // --- Cuts & Timeline ---
        ToolSpec {
            name: "cut_by_words".into(),
            description: "Cut a contiguous span of transcript words by wordId on one source clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId", "fromWordId", "toWordId"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "fromWordId": {"type": "string"},
                    "toWordId": {"type": "string"},
                    "reason": {"type": "string"},
                    "approve": {"type": "boolean"},
                    "note": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "cut_by_time".into(),
            description: "Cut an exact millisecond range [startMs, endMs] on a source clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId", "startMs", "endMs"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "reason": {"type": "string"},
                    "approve": {"type": "boolean"},
                    "note": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "approve_cuts".into(),
            description: "Approve one or more proposed or undone cuts by cutId.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["cutIds"],
                "properties": {
                    "cutIds": {"type": "array", "minItems": 1, "items": {"type": "string"}},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "reject_cuts".into(),
            description: "Reject (mark undone / keep footage) one or more cuts by cutId.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["cutIds"],
                "properties": {
                    "cutIds": {"type": "array", "minItems": 1, "items": {"type": "string"}},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "restore_range".into(),
            description: "Restore cut footage over [startMs, endMs] on a source clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId", "startMs", "endMs"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "trim_cut".into(),
            description: "Adjust an existing cut's source startMs and endMs boundaries.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["cutId", "startMs", "endMs"],
                "properties": {
                    "cutId": {"type": "string"},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name:"trim_clip_edge".into(), description:"Move the in-point or out-point of an existing kept clip in source-local flicks. Use exact clip endpoints. Locked cuts, adjacent clips and minimum duration are respected.".into(),
            read_only:false, destructive:false, input_schema:json!({"type":"object","required":["sourceId","clipStartFlicks","clipEndFlicks","trimStart","targetFlicks"],"properties":{
                "instanceId":{"type":"string"},"sourceId":{"type":"string"},"clipStartFlicks":{"type":"integer","minimum":0},"clipEndFlicks":{"type":"integer","minimum":1},
                "trimStart":{"type":"boolean"},"targetFlicks":{"type":"integer"},"expectedRevision":{"type":"integer","minimum":0},"idempotencyKey":{"type":"string"}
            },"additionalProperties":false})
        },
        ToolSpec {
            name: "split_clip".into(),
            description: "Split a kept clip at source timestamp atMs so each side can be edited or animated independently.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId", "atMs"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "atMs": {"type": "number", "minimum": 0},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "reorder_clips".into(),
            description: "Reorder the project's source clips by providing the complete ordered list of sourceIds.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceIds"],
                "properties": {
                    "sourceIds": {"type": "array", "minItems": 1, "items": {"type": "string"}},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "run_auto_cleanup".into(),
            description: "Run Ugli's deterministic local cleanup rules (long pauses with silent-demo protection, filler words, and repeated retakes) and insert resulting cuts.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "paceMode": {"type": "string", "enum": ["natural", "fast", "faster"], "description": "Pause threshold preset: natural (800ms), fast (500ms), faster (300ms)."},
                    "includePauses": {"type": "boolean"},
                    "includeFillers": {"type": "boolean"},
                    "includeRetakes": {"type": "boolean"},
                    "approve": {"type": "boolean", "description": "Approve inserted cuts immediately (default: true)."},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "undo".into(),
            description: "Undo the most recent edit transaction in the active Ugli project (works across both live Studio sessions and stateless MCP / Lite edits).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "redo".into(),
            description: "Redo the most recently undone edit transaction in the active Ugli project (works across both live Studio sessions and stateless MCP / Lite edits).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "expectedRevision": {"type": "integer", "minimum": 0}
                },
                "additionalProperties": false
            }),
        },
        // --- Composition ---
        ToolSpec {
            name: "get_recording_layouts".into(),
            description: "Inspect screen/camera PictureLayout defaults and timed layout sections for all or one source.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_recording_layout".into(),
            description: "Update screen/camera PictureLayout for an entire source or specific millisecond ranges.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "ranges": {"type": "array", "items": {"type": "object"}},
                    "layout": {"type": "object"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_project_canvas".into(),
            description: "Switch the project aspect ratio / canvas (Legacy, Landscape16x9, Vertical9x16, Square1x1).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["canvas"],
                "properties": {
                    "canvas": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_source_framing".into(),
            description: "Update crop/fit framing mode, offsetX, offsetY, and rotation override for a source clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["sourceId", "mode"],
                "properties": {
                    "sourceId": {"type": "string"},
                    "mode": {"type": "string"},
                    "offsetX": {"type": "number"},
                    "offsetY": {"type": "number"},
                    "rotationOverride": {"type": "integer"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_text_templates".into(),
            description: "List built-in CapCut-style text template presets with typography, pill, outline, and shadow styles.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "apply_text_template".into(),
            description: "Insert a new timed text overlay from a built-in text template (source-local or sequence-clock) or restyle an existing timed text overlay by ID, including bundled SIL OFL-1.1 `fontId` and 19 In/Out/Loop animation presets.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["templateId"],
                "properties": {
                    "templateId": {"type": "string"},
                    "textId": {"type": "string", "description": "Optional existing timed text ID to restyle in place."},
                    "sourceId": {"type": "string", "description": "Target source UUID when inserting a source-local text (defaults to first source; optional when editedStartMs/editedEndMs are set)."},
                    "instanceId": {"type": "string"},
                    "label": {"type": "string"},
                    "behindSubject": {"type": "boolean"},
                    "text": {"type": "string", "description": "Optional custom copy (defaults to template sample text)."},
                    "fontId": {"type": "string", "description": "Optional bundled SIL OFL-1.1 font ID or family name (e.g. `font.space_grotesk`, `font.anton`)."},
                    "italic": {"type": "boolean"},
                    "startMs": {"type": "number", "minimum": 0},
                    "endMs": {"type": "number", "minimum": 0},
                    "editedStartMs": {"type": "number", "minimum": 0, "description": "Optional sequence-clock start in ms allowing titles to span freely across multi-clip cuts."},
                    "editedEndMs": {"type": "number", "minimum": 0, "description": "Optional sequence-clock end in ms allowing titles to span freely across multi-clip cuts."},
                    "anchoredWordId": {"type": "string", "description": "Optional transcript word UUID anchoring this text overlay's start time."},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "width": {"type": "number"},
                    "scale": {"type": "number"},
                    "rotationDeg": {"type": "number"},
                    "opacity": {"type": "number"},
                    "entrancePreset": {"type": "string", "description": "Optional entrance/kinetic animation preset (`anim.pop`, `anim.spring`, `anim.slide_in`, `anim.typewriter`, `anim.word_stagger`, etc.)."},
                    "exitPreset": {"type": "string", "description": "Optional exit animation preset (`anim.fade_out`, `anim.slide_out`, etc.)."},
                    "loopPreset": {"type": "string", "description": "Optional loop/emphasis animation preset (`anim.pulse`, `anim.shake`)."},
                    "animationParams": {"type": "object", "description": "Optional structured parameters for the selected animation preset (`durationMs`, `easing`, `stiffness`, `cps`, etc.)."},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_timed_text".into(),
            description: "List all timed text overlays in the project with their IDs, time spans, positions, and styles.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "upsert_timed_text".into(),
            description: "Create or update a timed text overlay on the timeline.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "object"},
                    "order": {"type": "string", "enum": ["preserve", "front", "back"]},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_timed_text".into(),
            description: "Remove a timed text overlay by ID.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "reorder_timed_text".into(),
            description: "Move a timed text overlay to the front or back of the overlay stack.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id", "order"],
                "properties": {
                    "id": {"type": "string"},
                    "order": {"type": "string", "enum": ["front", "back", "preserve"]},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_clip_animation".into(),
            description: "Set or clear a declarative MotionScene v2 clip animation for a clip scope. Accepts `{ scope, animation }`, `{ scope, scene }`, or bare `{ scope, title, layers }` (omit animation/scene/layers or pass `animation: null` to clear).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["scope"],
                "properties": {
                    "id": { "type": "string", "description": "Optional stable animation ID (auto-generated if omitted)." },
                    "label": { "type": "string", "maxLength": 120, "description": "Optional human-readable label (e.g. 'Intro Identity Card')." },
                    "scope": {
                        "type": "object",
                        "required": ["source", "start", "end"],
                        "properties": {
                            "source": { "type": "string", "description": "Source UUIDv7 string." },
                            "start": { "type": "integer", "minimum": 0, "description": "Source start in flicks (705600000 flicks/sec)." },
                            "end": { "type": "integer", "minimum": 1, "description": "Source end in flicks (must be > start)." }
                        },
                        "additionalProperties": false
                    },
                    "animation": {
                        "type": ["object", "null"],
                        "description": "Full ClipAnimation `{ scope, scene, reference?, image? }`, bare scene `{ title, layers }`, or `null` to clear.",
                        "properties": {
                            "id": { "type": "string", "description": "Optional stable animation ID (auto-generated if omitted)." },
                    "label": { "type": "string", "maxLength": 120, "description": "Optional human-readable label (e.g. 'Intro Identity Card')." },
                    "scope": {
                                "type": "object",
                                "required": ["source", "start", "end"],
                                "properties": {
                                    "source": { "type": "string" },
                                    "start": { "type": "integer", "minimum": 0 },
                                    "end": { "type": "integer", "minimum": 1 }
                                }
                            },
                            "scene": { "$ref": "#/$defs/scene" },
                            "title": { "type": "string" },
                            "layers": { "type": "array", "items": { "$ref": "#/$defs/layer" } },
                            "image": { "type": ["string", "null"] }
                        }
                    },
                    "scene": { "$ref": "#/$defs/scene" },
                    "title": { "type": "string", "description": "Shorthand bare MotionScene title when `scope` is at top level." },
                    "layers": { "type": "array", "items": { "$ref": "#/$defs/layer" }, "description": "Shorthand bare MotionScene layers when `scope` is at top level." },
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "$defs": {
                    "scene": {
                        "type": "object",
                        "required": ["title", "layers"],
                        "properties": {
                            "title": { "type": "string", "minLength": 1, "maxLength": 160 },
                            "layers": { "type": "array", "minItems": 1, "maxItems": 64, "items": { "$ref": "#/$defs/layer" } }
                        },
                        "additionalProperties": false
                    },
                    "layer": {
                        "type": "object",
                        "required": ["name", "kind", "color", "width", "height", "start", "end", "keys"],
                        "properties": {
                            "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                            "kind": { "type": "string", "enum": ["rectangle", "pill", "ellipse", "polygon", "line", "text", "image", "icon", "asset"] },
                            "text": { "type": "string", "maxLength": 512 },
                            "color": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                            "width": { "type": "number", "exclusiveMinimum": 0, "maximum": 2 },
                            "height": { "type": "number", "exclusiveMinimum": 0, "maximum": 2 },
                            "start": { "type": "number", "minimum": 0, "description": "Layer start in seconds relative to scope.start." },
                            "end": { "type": "number", "exclusiveMinimum": 0, "description": "Layer end in seconds relative to scope.start." },
                            "points": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["x", "y"],
                                    "properties": { "x": { "type": "number", "minimum": 0, "maximum": 1 }, "y": { "type": "number", "minimum": 0, "maximum": 1 } }
                                }
                            },
                            "keys": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": 64,
                                "items": { "$ref": "#/$defs/keyframe" }
                            },
                            "corner_radius": { "type": "number", "minimum": 0, "maximum": 100 },
                            "shadow_opacity": { "type": "number", "minimum": 0, "maximum": 1 },
                            "shadow_blur": { "type": "number", "minimum": 0, "maximum": 80 },
                            "border_color": { "type": ["string", "null"], "pattern": "^#[0-9a-fA-F]{6}$" },
                            "border_width": { "type": "number", "minimum": 0, "maximum": 32 },
                            "backdrop_blur": { "type": "number", "minimum": 0, "maximum": 64 },
                            "gradient_end_color": { "type": ["string", "null"], "pattern": "^#[0-9a-fA-F]{6}$" },
                            "font_family": { "type": "string", "enum": ["Sans", "Serif", "Mono"] },
                            "font_weight": { "type": "integer", "minimum": 400, "maximum": 900 },
                            "letter_spacing": { "type": "number", "minimum": -20, "maximum": 40 },
                            "alignment": { "type": "string", "enum": ["Left", "Center", "Right"] },
                            "uppercase": { "type": "boolean" },
                            "stroke_color": { "type": ["string", "null"], "pattern": "^#[0-9a-fA-F]{6}$" },
                            "stroke_width": { "type": "number", "minimum": 0, "maximum": 16 },
                            "reveal": { "type": "string", "enum": ["none", "fade", "wipe_right", "slide_up_mask", "typewriter", "word_pop"] },
                            "icon_name": { "type": ["string", "null"], "enum": ["ugli_mark", "arrow_right", "sparkle", "check", "command_key", null] },
                            "asset_path": { "type": ["string", "null"], "description": "Local PNG/SVG asset path for kind=`asset`." }
                        }
                    },
                    "keyframe": {
                        "type": "object",
                        "required": ["at", "x", "y", "scale", "rotation", "opacity"],
                        "properties": {
                            "at": { "type": "number", "minimum": 0, "maximum": 1 },
                            "x": { "type": "number", "minimum": -2, "maximum": 3 },
                            "y": { "type": "number", "minimum": -2, "maximum": 3 },
                            "scale": { "type": "number", "minimum": 0, "maximum": 8 },
                            "rotation": { "type": "number", "minimum": -7200, "maximum": 7200 },
                            "opacity": { "type": "number", "minimum": 0, "maximum": 1 },
                            "easing": {
                                "type": "object",
                                "required": ["kind"],
                                "properties": {
                                    "kind": { "type": "string", "enum": ["linear", "ease_in_out", "cubic_bezier", "spring"] },
                                    "x1": { "type": "number" },
                                    "y1": { "type": "number" },
                                    "x2": { "type": "number" },
                                    "y2": { "type": "number" },
                                    "stiffness": { "type": "number", "minimum": 20, "maximum": 600 },
                                    "damping": { "type": "number", "minimum": 4, "maximum": 60 }
                                }
                            }
                        }
                    }
                },
                "additionalProperties": false
            }),
        },
        // --- Captions & Delivery ---
        ToolSpec {
            name: "set_captions_enabled".into(),
            description: "Enable or disable captions on the project.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["enabled"],
                "properties": {
                    "enabled": {"type": "boolean"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_caption_style".into(),
            description: "Update caption visual preset (including 10 zero-retranscribe short-form `libass` viral styles `cap.standard_multiline`..`cap.cinematic_sub` + `cap.depth_hero`), font, placement (`yNorm`), and kinetic options (`maxWordsPerCue: 1..=8`, `activeWordHighlight`, `highlightColor`, `highlightStyle: color | pill | scale_pop`). Supports partial updates merged onto the current style with 0 retranscription.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["style"],
                "properties": {
                    "style": {
                        "type": "object",
                        "properties": {
                            "preset": { "type": "string", "description": "Base preset (`clean | bold | boxed`) or viral preset ID/slug (`cap.active_word_pill`, `single_word_punch`, `karaoke_fill`, `keyword_emphasis`, `pop_bounce`, `word_reveal`, `minimal_creator`, `bold_creator`, `cinematic_sub`, `standard_multiline`, `depth_hero`)." },
                            "viralPreset": { "type": ["string", "null"], "description": "Short-form viral caption preset ID or UI label (`cap.active_word_pill`, `cap.single_word_punch`, `cap.karaoke_fill`, `cap.keyword_emphasis`, `cap.pop_bounce`, `cap.word_reveal`, `cap.minimal_creator`, `cap.bold_creator`, `cap.cinematic_sub`, `cap.standard_multiline`, `cap.depth_hero`)." },
                            "presetId": { "type": ["string", "null"], "description": "Alias for `viralPreset`." },
                            "size": { "type": ["string", "number"], "description": "`small | medium | large` or numeric font size in 1080-reference px (`18..=160`)." },
                            "fontSize": { "type": ["number", "string", "null"], "description": "Caption font size in 1080-reference px (`18..=160`) or `small | medium | large`." },
                            "fontSizePx": { "type": ["number", "null"], "minimum": 18.0, "maximum": 160.0, "description": "Explicit caption font size in 1080-reference px (`18..=160`)." },
                            "background": { "type": "string", "enum": ["shadow", "box", "none"] },
                            "position": { "type": "string", "enum": ["bottom", "top"] },
                            "yNorm": { "type": ["number", "null"], "minimum": 0.05, "maximum": 0.95, "description": "Normalized vertical placement (`0.05..=0.95`, e.g. `0.78` for 9:16 Reels safe zone)." },
                            "color": { "type": "string", "enum": ["white", "yellow", "lime", "sky"] },
                            "avoidBubble": { "type": "boolean" },
                            "maxWordsPerCue": { "type": ["integer", "null"], "minimum": 1, "maximum": 8, "description": "Short-form word chunk cap (`1` for single-word punch, `2..=8` words per cue, or `null` for 2-line sentence grouping)." },
                            "activeWordHighlight": { "type": "boolean", "description": "Highlight the actively spoken word in live preview and export burn-in." },
                            "highlightColor": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$", "description": "Hex highlight color (default #FF5500)." },
                            "highlightStyle": { "type": "string", "enum": ["color", "pill", "scale_pop"] },
                            "fontId": { "type": ["string", "null"], "description": "Optional bundled SIL OFL-1.1 font ID or family name (e.g. `font.montserrat`, `font.anton`, `Space Grotesk`)." }
                        },
                        "additionalProperties": false
                    },
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_glossary".into(),
            description: "List all project caption glossary terms (custom spellings and brand names).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "add_glossary_term".into(),
            description: "Add or update a custom spelling term in the project caption glossary.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["term"],
                "properties": {
                    "term": {"type": "object"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "prepare_export_fcpxml".into(),
            description: "Check FCPXML export readiness (kept clips, duration, unreviewed cuts, missing media) without writing any files.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "export_subtitles".into(),
            description: "Policy-gated subtitle export (SRT or WebVTT) on the edited clock. Requires confirmExport=true to write to disk.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["format"],
                "properties": {
                    "format": {"type": "string", "enum": ["srt", "vtt"]},
                    "language": {"type":"string", "description":"Saved original or translated caption language."},
                    "outputPath": {"type": "string", "description": "Optional absolute output path (never overwrites source media)."},
                    "confirmExport": {"type": "boolean", "description": "Must be true to write a file to disk; omit or false to preview subtitles in-response."}
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "import_subtitles".into(),
            description: "Import an RFC-compliant `.srt` (SubRip) or `.vtt` (WebVTT) subtitle file or inline string onto the edited sequence clock or a target source clip (or into a secondary translation language track when `replaceTranscript=false`).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Optional sandbox-approved absolute path to a local `.srt` or `.vtt` file."},
                    "content": {"type": "string", "description": "Optional inline `.srt` or WebVTT content when importing directly without a file path."},
                    "format": {"type": "string", "enum": ["auto", "srt", "vtt"]},
                    "language": {"type": "string", "description": "Optional BCP-47 language code (e.g. `en`, `es`, `ar`, `hi`)."},
                    "clock": {"type": "string", "enum": ["edited", "source"]},
                    "sourceId": {"type": "string", "description": "Optional target source UUID when `clock` is `source`."},
                    "replaceTranscript": {"type": "boolean", "description": "Default true: import as primary canonical transcript; set false with a different `language` to import as a translation track."},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string"}
                },
                "additionalProperties": false
            }),
        },
    ]
}

fn execute_apply_text_template(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let template_id = args["templateId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("Missing required `templateId`."))?;
    let preset = crate::model::timed_text::find_text_template(template_id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown text template `{template_id}`.")))?;

    let apply_optional_overrides =
        |target: &mut crate::model::timed_text::TimedText| -> ToolResult<()> {
            if let Some(fid) = args["fontId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                target.style.font_id = Some(
                    crate::typography::canonical_font_id(fid).unwrap_or_else(|| fid.to_owned()),
                );
            }
            if let Some(italic) = args["italic"].as_bool() {
                target.style.italic = italic;
            }
            if let Some(scale) = args["scale"].as_f64() {
                target.scale = scale;
            }
            if let Some(rot) = args["rotationDeg"].as_f64() {
                target.rotation_deg = rot;
            }
            if let Some(op) = args["opacity"].as_f64() {
                target.opacity = op;
            }
            if let Some(wid) = args["anchoredWordId"].as_str().map(str::trim) {
                target.anchored_word_id = (!wid.is_empty()).then(|| wid.to_owned());
            }
            if let Some(p) = args["entrancePreset"].as_str().map(str::trim) {
                target.entrance_preset = if p.is_empty() || p.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(
                        crate::render::timed_text::canonical_text_animation_id(p)
                            .map(str::to_owned)
                            .unwrap_or_else(|| p.to_owned()),
                    )
                };
            }
            if let Some(p) = args["exitPreset"].as_str().map(str::trim) {
                target.exit_preset = if p.is_empty() || p.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(
                        crate::render::timed_text::canonical_text_animation_id(p)
                            .map(str::to_owned)
                            .unwrap_or_else(|| p.to_owned()),
                    )
                };
            }
            if let Some(p) = args["loopPreset"].as_str().map(str::trim) {
                target.loop_preset = if p.is_empty() || p.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(
                        crate::render::timed_text::canonical_text_animation_id(p)
                            .map(str::to_owned)
                            .unwrap_or_else(|| p.to_owned()),
                    )
                };
            }
            if let Some(params_val) = args.get("animationParams")
                && !params_val.is_null()
            {
                target.animation_params_json =
                    Some(serde_json::to_string(params_val).map_err(|e| {
                        ToolError::invalid(format!("Invalid animationParams: {e}"))
                    })?);
            }
            Ok(())
        };

    let item = if let Some(text_id) = args["textId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut existing = doc
            .project
            .timed_texts
            .iter()
            .find(|t| t.id == text_id)
            .cloned()
            .ok_or_else(|| ToolError::not_found(format!("Unknown timed text `{text_id}`.")))?;
        existing.style = preset.style.clone();
        if let Some(copy) = args["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            existing.text = copy.to_string();
        }
        if args.get("editedStartMs").is_some() != args.get("editedEndMs").is_some() {
            return Err(ToolError::invalid(
                "Both `editedStartMs` and `editedEndMs` are required when updating sequence-clock bounds.",
            ));
        }
        if let (Some(es_ms), Some(ee_ms)) =
            (args["editedStartMs"].as_f64(), args["editedEndMs"].as_f64())
        {
            existing.edited_start_flicks =
                Some((es_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64);
            existing.edited_end_flicks =
                Some((ee_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64);
        }
        if let Some(x) = args["x"].as_f64() {
            existing.x = x;
        }
        if let Some(y) = args["y"].as_f64() {
            existing.y = y;
        }
        if let Some(w) = args["width"].as_f64() {
            existing.width = w;
        }
        if let Some(bs) = args["behindSubject"].as_bool() {
            existing.behind_subject = bs;
        }
        if let Some(inst) = args["instanceId"].as_str() {
            existing.instance_id = (!inst.trim().is_empty()).then(|| inst.trim().to_owned());
        }
        if let Some(lbl) = args["label"].as_str() {
            existing.label = (!lbl.trim().is_empty()).then(|| lbl.trim().to_owned());
        }
        apply_optional_overrides(&mut existing)?;
        existing
    } else if args.get("editedStartMs").is_some() || args.get("editedEndMs").is_some() {
        let es_ms = args["editedStartMs"]
            .as_f64()
            .ok_or_else(|| ToolError::invalid("Both `editedStartMs` and `editedEndMs` are required for sequence-clock timed text."))?;
        let ee_ms = args["editedEndMs"]
            .as_f64()
            .ok_or_else(|| ToolError::invalid("Both `editedStartMs` and `editedEndMs` are required for sequence-clock timed text."))?;
        let es_flicks = (es_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
        let ee_flicks = (ee_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
        if es_flicks < 0 || ee_flicks <= es_flicks {
            return Err(ToolError::invalid(
                "`editedEndMs` must be greater than `editedStartMs >= 0`.",
            ));
        }
        let source_id_str = if let Some(sid) = args["sourceId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            doc.project
                .sources()
                .iter()
                .find(|s| s.id.as_uuid().to_string() == sid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{sid}`.")))?
                .id
                .as_uuid()
                .to_string()
        } else {
            String::new()
        };
        let copy = args["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&preset.sample_text)
            .to_string();
        let mut created = crate::model::timed_text::TimedText {
            id: uuid::Uuid::now_v7().to_string(),
            source_id: source_id_str,
            start_flicks: 0,
            end_flicks: 0,
            text: copy,
            x: args["x"].as_f64().unwrap_or(preset.default_x),
            y: args["y"].as_f64().unwrap_or(preset.default_y),
            width: args["width"].as_f64().unwrap_or(preset.default_width),
            style: preset.style.clone(),
            instance_id: args["instanceId"].as_str().map(str::to_string),
            label: args["label"].as_str().map(str::to_string),
            behind_subject: args["behindSubject"].as_bool().unwrap_or(false),
            edited_start_flicks: Some(es_flicks),
            edited_end_flicks: Some(ee_flicks),
            ..crate::model::timed_text::TimedText::default()
        };
        apply_optional_overrides(&mut created)?;
        created
    } else {
        let source = if let Some(sid) = args["sourceId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            doc.project
                .sources()
                .iter()
                .find(|s| s.id.as_uuid().to_string() == sid)
                .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{sid}`.")))?
        } else {
            doc.project
                .sources()
                .first()
                .ok_or_else(|| ToolError::not_found("Project has no sources."))?
        };
        let start_ms = args["startMs"].as_f64().unwrap_or(0.0).max(0.0);
        let default_end_ms =
            (start_ms + 3000.0).min(source.duration.0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64);
        let end_ms = args["endMs"].as_f64().unwrap_or(default_end_ms);
        let start_flicks = (start_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
        let end_flicks =
            ((end_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64).min(source.duration.0);
        if end_flicks <= start_flicks {
            return Err(ToolError::invalid(
                "endMs must be greater than startMs within source duration.",
            ));
        }
        let copy = args["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&preset.sample_text)
            .to_string();
        let mut created = crate::model::timed_text::TimedText {
            id: uuid::Uuid::now_v7().to_string(),
            source_id: source.id.as_uuid().to_string(),
            start_flicks,
            end_flicks,
            text: copy,
            x: args["x"].as_f64().unwrap_or(preset.default_x),
            y: args["y"].as_f64().unwrap_or(preset.default_y),
            width: args["width"].as_f64().unwrap_or(preset.default_width),
            style: preset.style.clone(),
            instance_id: args["instanceId"].as_str().map(str::to_string),
            label: args["label"].as_str().map(str::to_string),
            behind_subject: args["behindSubject"].as_bool().unwrap_or(false),
            ..crate::model::timed_text::TimedText::default()
        };
        apply_optional_overrides(&mut created)?;
        created
    };

    let op = json!({
        "op": "upsert_timed_text",
        "text": item,
        "order": "preserve",
    });
    let mut outcome = wrap_batch_call(
        doc,
        current_revision,
        args,
        &format!("Apply text template: {}", preset.name),
        vec![op],
        ctx,
    )?;
    if let Some(obj) = outcome.payload.as_object_mut() {
        obj.insert("templateId".into(), json!(preset.id));
        obj.insert("timedText".into(), json!(item));
    }
    Ok(outcome)
}

fn wrap_batch_call(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    label: &str,
    operations: Vec<Value>,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let mut batch_obj = Map::new();
    batch_obj.insert("label".into(), json!(label));
    batch_obj.insert("operations".into(), Value::Array(operations));
    if let Some(rev) = args.get("expectedRevision") {
        batch_obj.insert("expectedRevision".into(), rev.clone());
    }
    if let Some(key) = args.get("idempotencyKey") {
        batch_obj.insert("idempotencyKey".into(), key.clone());
    }
    batch::execute_with_context(doc, current_revision, &Value::Object(batch_obj), ctx)
}

fn forward_single_op(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    op_name: &str,
    label: &str,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let mut op = args
        .as_object()
        .cloned()
        .ok_or_else(|| ToolError::invalid("Arguments must be a JSON object."))?;
    op.remove("expectedRevision");
    op.remove("idempotencyKey");
    op.insert("op".into(), json!(op_name));
    wrap_batch_call(
        doc,
        current_revision,
        args,
        label,
        vec![Value::Object(op)],
        ctx,
    )
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "list_projects" => execute_list_projects(args, ctx),
        "get_active_project" => Ok(ToolOutcome {
            payload: json!({
                "projectPath": ctx.project_path.map(|p| p.to_string_lossy().into_owned()),
                "summary": project_summary(doc, current_revision),
            }),
            mutated: false,
            undo_label: String::new(),
        }),
        "get_project_state" => execute_project_state(doc, current_revision),
        "cut_by_words" => forward_single_op(
            doc,
            current_revision,
            args,
            "cut_by_words",
            "Cut words",
            ctx,
        ),
        "cut_by_time" => {
            forward_single_op(doc, current_revision, args, "cut_by_time", "Cut range", ctx)
        }
        "approve_cuts" => execute_bulk_cut_status(
            doc,
            current_revision,
            args,
            CutStatus::Approved,
            "Approve cuts",
            ctx,
        ),
        "reject_cuts" => execute_bulk_cut_status(
            doc,
            current_revision,
            args,
            CutStatus::Undone,
            "Reject cuts",
            ctx,
        ),
        "restore_range" => forward_single_op(
            doc,
            current_revision,
            args,
            "restore_range",
            "Restore range",
            ctx,
        ),
        "trim_cut" => forward_single_op(doc, current_revision, args, "trim_cut", "Trim cut", ctx),
        "trim_clip_edge" => forward_single_op(
            doc,
            current_revision,
            args,
            "trim_clip_edge",
            "Trim clip edge",
            ctx,
        ),
        "split_clip" => {
            forward_single_op(doc, current_revision, args, "split_clip", "Split clip", ctx)
        }
        "reorder_clips" => forward_single_op(
            doc,
            current_revision,
            args,
            "reorder_clips",
            "Reorder clips",
            ctx,
        ),
        "run_auto_cleanup" => execute_auto_cleanup(doc, current_revision, args, ctx),
        "undo" => super::context::execute_stateless_undo(doc, current_revision, args),
        "redo" => super::context::execute_stateless_redo(doc, current_revision, args),
        "get_recording_layouts" => {
            let filter = args.get("sourceId").and_then(Value::as_str);
            let layouts: Vec<_> = doc
                .project
                .recording_layouts
                .iter()
                .filter(|l| filter.is_none_or(|f| l.source_id == f))
                .collect();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "layouts": layouts,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "set_recording_layout" => forward_single_op(
            doc,
            current_revision,
            args,
            "set_recording_layout",
            "Update recording layout",
            ctx,
        ),
        "set_project_canvas" => forward_single_op(
            doc,
            current_revision,
            args,
            "set_canvas",
            "Change canvas format",
            ctx,
        ),
        "set_source_framing" => forward_single_op(
            doc,
            current_revision,
            args,
            "set_source_framing",
            "Update framing",
            ctx,
        ),
        "list_text_templates" => {
            let templates = crate::model::timed_text::builtin_text_templates();
            let animations = crate::render::timed_text::builtin_text_animation_presets();
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "count": templates.len(),
                    "templates": templates,
                    "animationCount": animations.len(),
                    "animations": animations,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "apply_text_template" => execute_apply_text_template(doc, current_revision, args, ctx),
        "list_timed_text" => Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "count": doc.project.timed_texts.len(),
                "timedTexts": doc.project.timed_texts,
            }),
            mutated: false,
            undo_label: String::new(),
        }),
        "upsert_timed_text" => forward_single_op(
            doc,
            current_revision,
            args,
            "upsert_timed_text",
            "Update timed text",
            ctx,
        ),
        "delete_timed_text" => forward_single_op(
            doc,
            current_revision,
            args,
            "delete_timed_text",
            "Delete timed text",
            ctx,
        ),
        "reorder_timed_text" => forward_single_op(
            doc,
            current_revision,
            args,
            "reorder_timed_text",
            "Reorder timed text",
            ctx,
        ),
        "set_clip_animation" => {
            let mut normalized = args.clone();
            if let Some(obj) = normalized.as_object_mut() {
                let explicit_id = obj.remove("id");
                let explicit_label = obj.remove("label");
                let scope_val = obj.get("scope").cloned();
                if let Some(scope) = scope_val {
                    // Accept `{ scope, scene }` OR bare `{ scope, title, layers }` OR `{ scope, animation: { title, layers } }`!
                    if let Some(scene) = obj.remove("scene") {
                        obj.insert(
                            "animation".into(),
                            json!({ "scope": scope, "scene": scene }),
                        );
                    } else if obj.get("animation").is_none()
                        && obj.contains_key("title")
                        && obj.contains_key("layers")
                    {
                        let title = obj.remove("title").unwrap_or_else(|| json!(""));
                        let layers = obj.remove("layers").unwrap_or_else(|| json!([]));
                        obj.insert(
                            "animation".into(),
                            json!({ "scope": scope, "scene": { "title": title, "layers": layers } }),
                        );
                    } else if let Some(anim) = obj.get("animation").cloned()
                        && anim.is_object()
                        && anim.get("scene").is_none()
                        && anim.get("title").is_some()
                        && anim.get("layers").is_some()
                    {
                        obj.insert("animation".into(), json!({ "scope": scope, "scene": anim }));
                    }
                    if let Some(anim_obj) = obj.get_mut("animation").and_then(Value::as_object_mut)
                    {
                        if let Some(id_val) = explicit_id
                            && anim_obj.get("id").is_none()
                        {
                            anim_obj.insert("id".into(), id_val);
                        }
                        if let Some(label_val) = explicit_label
                            && anim_obj.get("label").is_none()
                        {
                            anim_obj.insert("label".into(), label_val);
                        }
                    }
                }
            }
            forward_single_op(
                doc,
                current_revision,
                &normalized,
                "set_clip_animation",
                "Update clip animation",
                ctx,
            )
        }
        "set_captions_enabled" => {
            let enabling = args["enabled"].as_bool() == Some(true);
            let mut outcome = forward_single_op(
                doc,
                current_revision,
                args,
                "set_captions_enabled",
                "Toggle captions",
                ctx,
            )?;
            if enabling && doc.captions.style == crate::captions::Style::default() {
                let effective = crate::memory::resolve_document_effective_style(doc, None);
                let mut candidate = doc.captions.style.clone();
                crate::memory::apply_caption_style_defaults(&mut candidate, None, &effective);
                if candidate != doc.captions.style && candidate.valid() {
                    doc.captions.style = candidate;
                    outcome.mutated = true;
                }
            }
            Ok(outcome)
        }
        "set_caption_style" => forward_single_op(
            doc,
            current_revision,
            args,
            "set_caption_style",
            "Update caption style",
            ctx,
        ),
        "list_glossary" => Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "count": doc.captions.glossary.len(),
                "terms": doc.captions.glossary,
            }),
            mutated: false,
            undo_label: String::new(),
        }),
        "add_glossary_term" => forward_single_op(
            doc,
            current_revision,
            args,
            "add_glossary_term",
            "Add glossary term",
            ctx,
        ),
        "prepare_export_fcpxml" => execute_prepare_export_fcpxml(doc, current_revision),
        "export_subtitles" => execute_export_subtitles(doc, current_revision, args),
        "import_subtitles" => execute_import_subtitles(doc, current_revision, args, ctx),
        _ => Err(ToolError::not_found(format!("Unknown Ugli tool `{name}`."))),
    }
}

fn execute_list_projects(args: &Value, ctx: &ToolContext<'_>) -> ToolResult<ToolOutcome> {
    let dir: PathBuf = if let Some(raw) = args.get("directory").and_then(Value::as_str) {
        super::security::SandboxPolicy::from_env_or_os(false)
            .validate_directory_path(raw)
            .map_err(ToolError::from)?
    } else if let Some(parent) = ctx.project_path.and_then(Path::parent) {
        parent.to_path_buf()
    } else if cfg!(target_os = "macos")
        && let Some(home) = std::env::var_os("HOME")
    {
        PathBuf::from(home).join("Movies").join("Ugli")
    } else if let Some(os_paths) = crate::settings::paths::OsPaths::resolve() {
        os_paths.projects_dir
    } else {
        return Err(ToolError::not_found(
            "Could not determine projects directory.",
        ));
    };

    let catalog = if args.get("directory").is_none() {
        crate::project::catalog::saved_catalog()
    } else {
        None
    };
    let (dir, recents) = catalog.map_or_else(
        || (dir.clone(), vec![]),
        |saved| {
            (
                saved
                    .folder
                    .map(PathBuf::from)
                    .unwrap_or_else(|| dir.clone()),
                saved.recents,
            )
        },
    );
    let projects: Vec<_> = crate::project::catalog::project_library_catalog(Some(dir.to_string_lossy().into_owned()),recents)
        .into_iter().map(|item| json!({
            "name": item.name, "path": item.path, "modifiedEpochSecs": item.modified.map(|t| t as u64),
            "recordings": item.recordings, "durationSeconds": item.duration,"available":item.available,"recovered":item.recovered,"readOnly":item.read_only,"missingMedia":item.missing_media
        })).collect();

    Ok(ToolOutcome {
        payload: json!({
            "directory": dir.to_string_lossy(),
            "count": projects.len(),
            "projects": projects,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_project_state(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let kept = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute kept clips: {e}")))?;
    let mut edited_cursor = 0i64;
    let clips: Vec<Value> = kept
        .iter()
        .enumerate()
        .map(|(idx, k)| {
            let dur = k.range.duration().0;
            let e_start = edited_cursor;
            edited_cursor += dur;
            json!({
                "index": idx,
                "instanceId": k.instance_id,
                "sourceId": k.source_id.as_uuid().to_string(),
                "sourceStartMs": flicks_to_ms(k.range.start().0),
                "sourceEndMs": flicks_to_ms(k.range.end().0),
                "editedStartMs": flicks_to_ms(e_start),
                "editedEndMs": flicks_to_ms(edited_cursor),
                "durationMs": flicks_to_ms(dur),
            })
        })
        .collect();
    let selectable: Vec<_> =
        crate::cutlist::mapping::TimelineMap::for_project(&doc.project, &doc.cuts)
            .map_err(|e| ToolError::invalid(e.to_string()))?
            .selectable()
            .into_iter()
            .map(|clip| {
                let mut obj = serde_json::Map::new();
                if let Some(inst) = clip.instance_id {
                    obj.insert("instanceId".into(), json!(inst));
                }
                obj.insert("sourceId".into(), json!(clip.source_id));
                obj.insert("clipStartFlicks".into(), json!(clip.start));
                obj.insert("clipEndFlicks".into(), json!(clip.end));
                Value::Object(obj)
            })
            .collect();
    let cuts: Vec<Value> = doc
        .cuts
        .all()
        .map(|c| {
            json!({
                "id": c.id.as_uuid().to_string(),
                "sourceId": c.source_id.as_uuid().to_string(),
                "startMs": flicks_to_ms(c.range.start().0),
                "endMs": flicks_to_ms(c.range.end().0),
                "reason": c.reason,
                "origin": c.origin,
                "status": c.status,
                "locked": c.locked,
                "note": c.note,
            })
        })
        .collect();
    let animations: Vec<Value> = doc
        .project
        .animations
        .iter()
        .map(|a| {
            json!({
                "id": a.stable_id(),
                "label": a.display_label(),
                "sourceId": a.scope.source.as_uuid().to_string(),
                "startMs": flicks_to_ms(a.scope.start),
                "endMs": flicks_to_ms(a.scope.end),
                "title": a.scene.title,
                "layers": a.scene.layers.len(),
                "layerNames": a.scene.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();

    let resolved_audio_clips: Vec<Value> = crate::model::audio_mix::resolve_audio_clips_with_words(
        &doc.project,
        &doc.cuts,
        &doc.words,
    )
    .into_iter()
    .map(|r| {
        let mut v = serde_json::to_value(&r.clip).unwrap_or_else(|_| json!({}));
        if let Some(obj) = v.as_object_mut() {
            obj.insert("resolvedStartMs".into(), json!(r.resolved_start_ms));
            obj.insert("resolvedEndMs".into(), json!(r.resolved_end_ms));
            if let Some(hit_ms) = r.anchor_hit_ms {
                obj.insert("anchorHitMs".into(), json!(hit_ms));
            }
            obj.insert("anchorResolved".into(), json!(r.anchor_resolved));
            obj.insert("suppressedOrphan".into(), json!(r.suppressed_orphan));
        }
        v
    })
    .collect();
    let summary = project_summary(doc, current_revision);
    let edited_duration_ms = summary["editedDurationMs"].clone();
    let rendered_duration_ms = summary["renderedDurationMs"].clone();
    Ok(ToolOutcome {
        payload: json!({
            "summary": summary,
            "editedDurationMs": edited_duration_ms,
            "renderedDurationMs": rendered_duration_ms,
            "keptClips": clips,
            "selectableClips": selectable,
            "cuts": cuts,
            "recordingLayouts": doc.project.recording_layouts,
            "timedTexts": doc.project.timed_texts,
            "animations": animations,
            "audioClips": resolved_audio_clips,
            "colorGrades": doc.project.color_grades,
            "transitions": doc.project.transitions,
            "zoomSections": doc.project.zoom_sections,
            "freezeFrames": doc.project.freeze_frames,
            "slateClips": doc.project.slate_clips,
            "speedSegments": doc.project.speed_segments,
            "clipTransforms": doc.project.clip_transforms,
            "reframeTracks": doc.project.reframe_tracks,
            "clipVfxStacks": doc.project.clip_vfx_stacks,
            "graphicAssets": doc.project.graphic_assets,
            "voicePolish": doc.project.voice_polish,
            "appliedTemplate": doc.project.applied_template,
            "captions": {
                "enabled": doc.captions.enabled,
                "language": doc.captions.language,
                "hideFillers": doc.captions.hide_fillers,
                "style": doc.captions.style,
                "appearance": doc.captions.visuals.style,
                "glossaryCount": doc.captions.glossary.len(),
            }
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_bulk_cut_status(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    status: CutStatus,
    label: &str,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let ids = args
        .get("cutIds")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::invalid("cutIds must be a non-empty array of strings."))?;
    if ids.is_empty() {
        return Err(ToolError::invalid(
            "cutIds must contain at least one cutId.",
        ));
    }
    let mut ops = Vec::with_capacity(ids.len());
    for item in ids {
        let cid = item
            .as_str()
            .ok_or_else(|| ToolError::invalid("Each entry in cutIds must be a string."))?;
        ops.push(json!({
            "op": "set_cut_status",
            "cutId": cid,
            "status": status,
        }));
    }
    wrap_batch_call(doc, current_revision, args, label, ops, ctx)
}

fn execute_auto_cleanup(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project revision changed (expected {expected}, current {current_revision})."
        )));
    }
    let pace_mode = args
        .get("paceMode")
        .and_then(Value::as_str)
        .unwrap_or("natural");
    let include_pauses = args
        .get("includePauses")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_fillers = args
        .get("includeFillers")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_retakes = args
        .get("includeRetakes")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let approve = args.get("approve").and_then(Value::as_bool).unwrap_or(true);

    let pause_threshold = match pace_mode {
        "natural" => Time(FLICKS_PER_SECOND * 8 / 10),
        "fast" => Time(FLICKS_PER_SECOND * 5 / 10),
        "faster" => Time(FLICKS_PER_SECOND * 3 / 10),
        other => {
            return Err(ToolError::invalid(format!(
                "Invalid paceMode `{other}`; expected natural, fast, or faster."
            )));
        }
    };
    let mut rule_cfg = ctx.rules.clone().unwrap_or_default();
    rule_cfg.pause_threshold = pause_threshold;
    let lang = crate::settings::language(&doc.captions.language)
        .or_else(|| crate::settings::language("en"));
    let mut configured_rule_cfg = rule_cfg.clone();
    let mut ambiguous_fillers: Vec<String> = Vec::new();
    if let Some(lang) = lang {
        for w in &lang.fillers {
            let lower = w.to_lowercase();
            if !configured_rule_cfg.fillers.contains(&lower) {
                configured_rule_cfg.fillers.push(lower);
            }
        }
        ambiguous_fillers = lang
            .ambiguous_fillers
            .iter()
            .map(|w| w.to_lowercase())
            .collect();
    }

    let mut candidate = doc.clone();
    let mut added_count = 0usize;
    let mut approved_existing_count = 0usize;
    let mut by_reason = json!({"pause": 0, "filler": 0, "retake": 0});

    for source in doc.project.sources() {
        let silence = ctx
            .silences
            .and_then(|m| m.get(&source.id).cloned())
            .or_else(|| {
                ctx.cache_root
                    .and_then(|r| ProjectCache::new(r, doc.project.id).ok())
                    .and_then(|c| c.source(source.id, &source.file_fingerprint).ok())
                    .and_then(|p| SilenceMap::read_cached(&p.silence).ok())
                    .map(|s| std::sync::Arc::new(s.clamped_to(source.duration)))
            });
        let screen_index = ctx
            .cache_root
            .and_then(|r| ProjectCache::new(r, doc.project.id).ok())
            .and_then(|c| c.source(source.id, &source.file_fingerprint).ok())
            .and_then(|p| ScreenEventIndex::read_cached(&p.screen_events).ok());

        let mut newly_active_ids = std::collections::HashSet::new();

        // Approve any already-proposed cuts matching the requested cleanup categories.
        if approve {
            let proposed_ids: Vec<_> = candidate
                .cuts
                .for_source(source.id)
                .iter()
                .filter(|c| {
                    c.status == CutStatus::Proposed
                        && !c.locked
                        && match c.reason {
                            crate::model::cut::CutReason::Pause => include_pauses,
                            crate::model::cut::CutReason::Filler
                            | crate::model::cut::CutReason::PossibleFiller => include_fillers,
                            _ => include_retakes,
                        }
                })
                .map(|c| (c.id, c.reason))
                .collect();
            for (cid, reason) in proposed_ids {
                if candidate.cuts.set_status(cid, CutStatus::Approved).is_ok() {
                    approved_existing_count += 1;
                    newly_active_ids.insert(cid);
                    let reason_key = match reason {
                        crate::model::cut::CutReason::Pause => "pause",
                        crate::model::cut::CutReason::Filler
                        | crate::model::cut::CutReason::PossibleFiller => "filler",
                        _ => "retake",
                    };
                    by_reason[reason_key] = json!(by_reason[reason_key].as_u64().unwrap_or(0) + 1);
                }
            }
        }

        let mut proposals = Vec::new();
        if include_pauses && let Some(s) = silence.as_deref() {
            proposals.extend(rules::pauses_with_words_and_screen_events(
                source,
                s,
                &rule_cfg,
                &doc.words,
                screen_index.as_ref(),
            ));
        }
        if include_fillers {
            if let Some(s) = silence.as_deref() {
                proposals.extend(rules::configured_fillers(
                    source,
                    &doc.words,
                    &configured_rule_cfg,
                    s,
                    &ambiguous_fillers,
                ));
            } else {
                proposals.extend(rules::fillers_with_audio(
                    source, &doc.words, &rule_cfg, None,
                ));
            }
        }
        if include_retakes {
            proposals.extend(rules::retakes::suggest(
                source,
                &doc.words,
                &doc.sentences,
                &rule_cfg,
                silence.as_deref(),
            ));
        }

        for mut cut in proposals {
            // Reset to clean proposal before CutList::add, then apply requested approval status.
            cut.status = CutStatus::Proposed;
            cut.locked = false;
            cut.user_edited = false;
            let reason_key = match cut.reason {
                crate::model::cut::CutReason::Pause => "pause",
                crate::model::cut::CutReason::Filler
                | crate::model::cut::CutReason::PossibleFiller => "filler",
                _ => "retake",
            };
            if let Ok(ids) = candidate.cuts.add(cut) {
                for id in ids {
                    if approve {
                        let _ = candidate.cuts.set_status(id, CutStatus::Approved);
                        newly_active_ids.insert(id);
                    }
                    added_count += 1;
                    by_reason[reason_key] = json!(by_reason[reason_key].as_u64().unwrap_or(0) + 1);
                }
            }
        }

        // Coalesce pauses, fillers, and retakes so no silence islands remain between cuts.
        rules::coalesce::absorb_adjacent_silence(
            source,
            &mut candidate.cuts,
            &doc.words,
            silence.as_deref(),
            &rule_cfg,
        );
        if !newly_active_ids.is_empty() {
            rules::coalesce::coalesce_agent_cuts(
                source,
                &mut candidate.cuts,
                &doc.words,
                silence.as_deref(),
                &rule_cfg,
                &newly_active_ids,
            );
        }
    }

    candidate
        .validate()
        .map_err(|e| ToolError::conflict(format!("Auto cleanup failed validation: {e}")))?;

    let mutated = candidate.cuts != doc.cuts;
    if mutated {
        candidate.captions.agent_revision = candidate.captions.agent_revision.saturating_add(1);
        *doc = candidate;
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "paceMode": pace_mode,
            "addedCuts": added_count + approved_existing_count,
            "newlyCreatedCuts": added_count,
            "approvedExistingCuts": approved_existing_count,
            "byReason": by_reason,
            "approved": approve,
        }),
        mutated,
        undo_label: "Auto cleanup".into(),
    })
}

fn execute_prepare_export_fcpxml(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let sources = doc.project.sources();
    if sources.is_empty() {
        return Err(ToolError::conflict("Import a recording before exporting."));
    }
    let kept = kept_ranges(sources, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute kept clips: {e}")))?;
    if kept.is_empty() {
        return Err(ToolError::conflict(
            "All footage is cut. Restore a section before exporting.",
        ));
    }
    let edited_flicks: i64 = kept.iter().map(|k| k.range.duration().0).sum();
    let unreviewed = doc
        .cuts
        .all()
        .filter(|c| c.status == CutStatus::Proposed)
        .count();
    let missing_media: Vec<String> = sources
        .iter()
        .filter(|s| !crate::project::relink::available(s))
        .map(|s| s.path.to_string_lossy().into_owned())
        .collect();

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "projectName": doc.project.name,
            "ready": missing_media.is_empty(),
            "clipCount": kept.len(),
            "editedDurationMs": flicks_to_ms(edited_flicks),
            "unreviewedCutCount": unreviewed,
            "missingMediaPaths": missing_media,
            "canvas": doc.project.canvas,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_export_subtitles(
    doc: &Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let format = args
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("format (`srt` or `vtt`) is required."))?;
    if !matches!(format, "srt" | "vtt") {
        return Err(ToolError::invalid("format must be `srt` or `vtt`."));
    }
    let confirm = args
        .get("confirmExport")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let output_path = args.get("outputPath").and_then(Value::as_str);

    if output_path.is_some() && !confirm {
        return Err(ToolError::conflict(
            "Subtitle file export is policy-gated: set confirmExport=true after user confirmation to write to disk.",
        ));
    }

    use captions::subtitles::{SubtitleRow, render_subtitle_rows, subtitle_rows};
    let lang = args
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or(&doc.captions.language);
    let translations = doc.captions.translations.get(lang);
    if lang != doc.captions.language && translations.is_none() {
        return Err(ToolError::invalid("No caption track for this language."));
    }
    let cues = subtitle_rows(
        captions::cues(doc)
            .into_iter()
            .filter(|c| !c.removed)
            .filter_map(|cue| {
                let text = if lang == doc.captions.language {
                    cue.lines.join("\n")
                } else {
                    translations?.get(&cue.id)?.text.clone()
                };
                Some(SubtitleRow {
                    id: cue.id,
                    text,
                    start: cue.edit_start,
                    end: cue.edit_end,
                })
            })
            .collect(),
        false,
    );
    let cue_count = cues.len();
    let content = render_subtitle_rows(
        cues,
        format == "vtt",
        lang,
        doc.captions.style.position == "top",
    );

    let mut written_path: Option<String> = None;
    if let Some(raw) = output_path {
        let src_paths: Vec<PathBuf> = doc
            .project
            .sources()
            .iter()
            .map(|s| s.path.clone())
            .collect();
        super::security::SandboxPolicy::from_env_or_os(false)
            .validate_deliverable_export_path(raw, confirm, &src_paths)
            .map_err(ToolError::from)?;
        let dest = Path::new(raw);
        crate::export::write::atomic(
            dest,
            content.as_bytes(),
            doc.project.sources(),
            false,
            format,
        )
        .map_err(|_| {
            ToolError::invalid(
                "Choose a new writable subtitle destination with the matching extension outside source media.",
            )
        })?;
        written_path = Some(dest.to_string_lossy().into_owned());
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "format": format,
            "cueCount": cue_count,
            "writtenPath": written_path,
            "content": content,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

/// Merges partial `style` updates cleanly onto `doc.captions.style`, applies any requested
/// short-form viral preset defaults (`0` retranscription!), and inherits omitted fields from
/// Editing DNA (`set_caption_style` & `apply_project_edits`).
pub(super) fn resolve_merged_caption_style(
    doc: &Document,
    raw_style_val: &Value,
) -> ToolResult<captions::Style> {
    let raw_patch = raw_style_val
        .as_object()
        .ok_or_else(|| ToolError::invalid("`style` must be a JSON object."))?;
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let mut normalized_patch = raw_patch.clone();

    // Resolve `viralPreset`, `presetId`, or a viral preset name passed in `preset`.
    let non_base_preset = normalized_patch
        .get("preset")
        .and_then(Value::as_str)
        .filter(|p| !matches!(*p, "clean" | "bold" | "boxed"))
        .map(str::to_owned);
    if non_base_preset.is_some() {
        normalized_patch.remove("preset");
    }
    let requested_viral = normalized_patch
        .remove("presetId")
        .or_else(|| normalized_patch.get("viralPreset").cloned())
        .or_else(|| non_base_preset.map(Value::String));

    let mut base_style = doc.captions.style.clone();
    if let Some(ref v_val) = requested_viral {
        if v_val.is_null() {
            base_style.viral_preset = None;
            normalized_patch.remove("viralPreset");
        } else if let Some(v_str) = v_val.as_str() {
            let trimmed = v_str.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                base_style.viral_preset = None;
                normalized_patch.remove("viralPreset");
            } else if let Some(spec) = crate::captions::viral::find_viral_caption_preset(trimmed) {
                crate::captions::viral::apply_viral_preset_defaults(&mut base_style, &spec);
                normalized_patch.remove("viralPreset");
            } else {
                // Preserve invalid string so `Style::valid()` rejects cleanly with atomic rollback.
                normalized_patch.insert("viralPreset".into(), Value::String(trimmed.to_owned()));
            }
        }
    } else {
        if normalized_patch.contains_key("preset") {
            base_style.viral_preset = None;
            base_style.max_words_per_cue = None;
        }
        crate::memory::apply_caption_style_defaults(
            &mut base_style,
            Some(&normalized_patch),
            &effective,
        );
    }

    // Normalize `fontSize` / `fontSizePx` / numeric `size` aliases onto `fontSizePx` + `size` token.
    if let Some(fpx_val) = normalized_patch
        .remove("fontSize")
        .or_else(|| normalized_patch.remove("fontSizePx"))
    {
        if fpx_val.is_null() {
            normalized_patch.insert("fontSizePx".into(), Value::Null);
        } else if let Some(px) = fpx_val.as_f64() {
            let clamped = px.clamp(18.0, 160.0);
            normalized_patch.insert("fontSizePx".into(), serde_json::json!(clamped));
            if !normalized_patch.contains_key("size") {
                let sz_tok = if clamped <= 54.0 {
                    "small"
                } else if clamped <= 72.0 {
                    "medium"
                } else {
                    "large"
                };
                normalized_patch.insert("size".into(), serde_json::json!(sz_tok));
            }
        } else if let Some(s_str) = fpx_val.as_str() {
            normalized_patch
                .entry("size".to_string())
                .or_insert_with(|| Value::String(s_str.to_owned()));
        }
    }
    if let Some(num_sz) = normalized_patch.get("size").and_then(Value::as_f64) {
        let clamped = num_sz.clamp(18.0, 160.0);
        let sz_tok = if clamped <= 54.0 {
            "small"
        } else if clamped <= 72.0 {
            "medium"
        } else {
            "large"
        };
        normalized_patch.insert("size".into(), serde_json::json!(sz_tok));
        normalized_patch.insert("fontSizePx".into(), serde_json::json!(clamped));
    }

    let mut current = serde_json::to_value(&base_style)
        .map_err(|e| ToolError::internal(format!("Could not serialize caption style: {e}")))?;
    if let Some(cur_obj) = current.as_object_mut() {
        for (k, v) in &normalized_patch {
            if v.is_null()
                && matches!(
                    k.as_str(),
                    "maxWordsPerCue" | "fontId" | "yNorm" | "viralPreset" | "fontSizePx"
                )
            {
                cur_obj.remove(k);
            } else {
                cur_obj.insert(k.clone(), v.clone());
            }
        }
    }
    serde_json::from_value(current)
        .map_err(|e| ToolError::invalid(format!("Invalid caption style: {e}")))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_import_subtitles_op(
    doc: &mut Document,
    raw_path: Option<&str>,
    raw_content: Option<&str>,
    format_arg: Option<&str>,
    language: Option<String>,
    clock: String,
    source_id: Option<String>,
    replace_transcript: bool,
) -> ToolResult<captions::import::SubtitleImportSummary> {
    let clean_path = raw_path.map(str::trim).filter(|s| !s.is_empty());
    let inline_content = raw_content.filter(|s| !s.trim().is_empty());

    if clean_path.is_some() == inline_content.is_some() {
        return Err(ToolError::invalid(
            "Provide exactly one of `path` (sandbox-approved `.srt`/`.vtt` file) or inline `content`.",
        ));
    }

    let (subtitle_text, inferred_ext) = if let Some(p_str) = clean_path {
        let safe_path = super::security::SandboxPolicy::from_env_or_os(false)
            .validate_read_path(p_str)
            .map_err(ToolError::from)?;
        let ext = safe_path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !matches!(ext.as_str(), "srt" | "vtt" | "webvtt") {
            return Err(ToolError::invalid(format!(
                "Subtitle file `{}` must have `.srt` or `.vtt` extension.",
                safe_path.display()
            )));
        }
        let meta = std::fs::metadata(&safe_path).map_err(|e| {
            ToolError::not_found(format!(
                "Subtitle file `{}` could not be read: {e}",
                safe_path.display()
            ))
        })?;
        if !meta.is_file() {
            return Err(ToolError::invalid("Subtitle path must be a regular file."));
        }
        if meta.len() > captions::import::MAX_SUBTITLE_IMPORT_BYTES as u64 {
            return Err(ToolError::invalid(
                "Subtitle file exceeds 10 MiB safety limit.",
            ));
        }
        let text = std::fs::read_to_string(&safe_path).map_err(|e| {
            ToolError::invalid(format!("Subtitle file must be valid UTF-8 text: {e}"))
        })?;
        let hint = if ext == "srt" {
            Some("srt")
        } else {
            Some("vtt")
        };
        (text, hint)
    } else {
        (inline_content.unwrap_or_default().to_owned(), None)
    };

    let format_hint = format_arg.or(inferred_ext);
    let parsed = captions::import::parse_subtitles_with_hint(&subtitle_text, format_hint)
        .map_err(ToolError::invalid)?;
    let opts = captions::import::SubtitleImportOptions {
        language,
        clock,
        source_id,
        replace_transcript,
    };
    captions::import::apply_imported_subtitles(doc, &parsed, &opts).map_err(ToolError::invalid)
}

fn execute_import_subtitles(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let mut outcome = forward_single_op(
        doc,
        current_revision,
        args,
        "import_subtitles",
        "Import subtitles",
        ctx,
    )?;
    if let Some(first_receipt) = outcome
        .payload
        .get("receipts")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .cloned()
        && let (Some(out_obj), Some(rec_obj)) =
            (outcome.payload.as_object_mut(), first_receipt.as_object())
    {
        for key in [
            "format",
            "target",
            "language",
            "importedCues",
            "importedWords",
            "previewCues",
        ] {
            if let Some(val) = rec_obj.get(key) {
                out_obj.insert(key.into(), val.clone());
            }
        }
    }
    Ok(outcome)
}
