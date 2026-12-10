//! Wave 5 pro finishing tools (B-roll overlays, masks, voice polish, music, color, export, templates).
use super::{ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    model::overlay::{
        MAX_MEDIA_OVERLAYS, MAX_REDACTION_MASKS, MaskEffect, MediaOverlay, OverlayKind,
        RedactionMask,
    },
    project::Document,
    time::FLICKS_PER_SECOND,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn audio_clip_anchor_schema() -> Value {
    json!({
        "type": "object",
        "description": "Optional declarative timing anchor locking this clip to a seam, source timestamp, spoken word, visual graphic event, or music beat.",
        "properties": {
            "kind": {
                "type": "string",
                "enum": ["seam", "source_time", "animation", "spoken_word", "visual_element", "music_beat"]
            },
            "seamIndex": { "type": "integer", "minimum": 0 },
            "sourceId": { "type": "string" },
            "sourceMs": { "type": "number", "minimum": 0 },
            "wordId": { "type": "string" },
            "snapEdge": { "type": "string", "enum": ["start_onset", "peak_vowel", "end"] },
            "elementId": { "type": "string" },
            "elementKind": { "type": "string", "enum": ["timed_text", "clip_animation", "graphic_clip", "media_overlay", "caption_cue"] },
            "eventKey": { "type": "string" },
            "progress01": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
            "musicClipId": { "type": "string" },
            "beatIndex": { "type": "integer", "minimum": 0 },
            "downbeatsOnly": { "type": "boolean" },
            "animationScope": {
                "type": "object",
                "required": ["source", "start", "end"],
                "properties": {
                    "source": { "type": "string" },
                    "start": { "type": "integer", "minimum": 0 },
                    "end": { "type": "integer", "minimum": 1 }
                }
            },
            "edge": { "type": "string", "enum": ["start", "end"] },
            "offsetMs": { "type": "integer" }
        },
        "required": ["kind"]
    })
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_media_overlays".into(),
            description:
                "List V2 and V3 layered video/image B-roll cutaways and floating cards on the timeline."
                    .into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "track": { "type": "string", "description": "Optional filter: V2 | V3" },
                    "trackIndex": { "type": "integer", "description": "Optional filter: 0 (V2) or 1 (V3)" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_media_overlay".into(),
            description: "Add a layered video or image clip onto track V2 (default) or V3 above V1."
                .into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "assetPath": { "type": "string" },
                    "assetId": { "type": "string", "description": "Optional catalog sticker (`sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`) or Lucide icon (`icon.<slug>`) ID." },
                    "stickerId": { "type": "string", "description": "Alias for `assetId` when placing a built-in Lottie sticker." },
                    "colorHex": { "type": "string", "description": "Optional #RRGGBB tint when placing an `icon.<slug>` vector overlay (default #FFFFFF)." },
                    "kind": { "type": "string", "description": "cutaway | floating_card" },
                    "track": { "type": "string", "description": "Video overlay layer: V2 (default) or V3 (renders above V2)" },
                    "trackIndex": { "type": "integer", "description": "0 for V2 (default), 1 for V3" },
                    "clock": { "type": "string", "enum": ["edited", "source"] },
                    "startMs": { "type": "number" },
                    "endMs": { "type": "number" },
                    "sourceOffsetMs": { "type": "integer", "description": "Optional start offset into overlay media in ms (for trimmed/split clips)" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "cornerRadius": { "type": "number" },
                    "shadowOpacity": { "type": "number" },
                    "opacity": { "type": "number" },
                    "fadeMs": { "type": "integer" },
                    "muteOverlayAudio": { "type": "boolean" },
                    "behindSubject": { "type": "boolean", "description": "Composite this overlay behind the ONNX-matted foreground speaker (GFX-09)." },
                    "graphicAssetId": { "type": "string", "description": "Optional Project.graphicAssets ID linked to this placement (GFX-03)." },
                    "anchor": { "type": "object", "description": "Optional GraphicAnchor (`edited_time`, `source_time`, or `transcript_word` ripple anchor, GFX-03)." },
                    "scale": { "type": "number", "minimum": 0.05, "maximum": 4.0 },
                    "rotationDeg": { "type": "number", "minimum": -360.0, "maximum": 360.0 },
                    "sourceInMs": { "type": "integer", "minimum": 0 },
                    "sourceOutMs": { "type": "integer", "minimum": 1 },
                    "zIndex": { "type": "integer", "minimum": -100, "maximum": 100 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_media_overlay".into(),
            description: "Update timing, layer (V2/V3), source offset, placement, or styling of an existing video/image overlay."
                .into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "track": { "type": "string", "description": "V2 | V3" },
                    "trackIndex": { "type": "integer", "description": "0 (V2) or 1 (V3)" },
                    "clock": { "type": "string", "enum": ["edited", "source"] },
                    "startMs": { "type": "number" },
                    "endMs": { "type": "number" },
                    "sourceOffsetMs": { "type": "integer" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "cornerRadius": { "type": "number" },
                    "shadowOpacity": { "type": "number" },
                    "opacity": { "type": "number" },
                    "fadeMs": { "type": "integer" },
                    "muteOverlayAudio": { "type": "boolean" },
                    "behindSubject": { "type": "boolean", "description": "Composite this overlay behind the ONNX-matted foreground speaker (GFX-09)." },
                    "graphicAssetId": { "type": "string" },
                    "anchor": { "type": "object" },
                    "scale": { "type": "number", "minimum": 0.05, "maximum": 4.0 },
                    "rotationDeg": { "type": "number", "minimum": -360.0, "maximum": 360.0 },
                    "sourceInMs": { "type": "integer", "minimum": 0 },
                    "sourceOutMs": { "type": ["integer", "null"], "minimum": 1 },
                    "zIndex": { "type": "integer", "minimum": -100, "maximum": 100 }
                },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_media_overlay".into(),
            description: "Remove a V2 or V3 media overlay by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_masks".into(),
            description: "List timed blur, pixelate, and spotlight redaction masks.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": { "sourceId": { "type": "string" } },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_mask".into(),
            description: "Add a timed blur, pixelate, or spotlight redaction mask to hide sensitive info or highlight a UI region.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "effect": { "type": "string", "description": "blur | pixelate | spotlight" },
                    "startMs": { "type": "integer" },
                    "endMs": { "type": "integer" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "cornerRadius": { "type": "number" },
                    "strength": { "type": "number" },
                    "dimOpacity": { "type": "number" }
                },
                "required": ["startMs", "endMs", "x", "y", "width", "height"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_mask".into(),
            description: "Update geometry, timing, or effect strength on an existing redaction mask.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "effect": { "type": "string" },
                    "startMs": { "type": "integer" },
                    "endMs": { "type": "integer" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "strength": { "type": "number" },
                    "dimOpacity": { "type": "number" }
                },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_mask".into(),
            description: "Delete a redaction mask by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "get_voice_polish".into(),
            description: "Read local voice polish (noise reduction, voice isolation, target LUFS loudness) settings.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_voice_polish".into(),
            description: "Configure local studio voice cleanup, 48 kHz DeepFilterNet3 studio voice isolation (`enhanceMode`: `off` | `clean_fast` | `studio_isolation`, `wetDryMix`: `0.0..=1.0`), and EBU R128 loudness normalization (-14 LUFS web / -16 LUFS podcast).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "enhanceMode": {
                        "type": "string",
                        "enum": ["off", "clean_fast", "studio_isolation"],
                        "description": "Studio voice enhancement mode (`off` default | `clean_fast` zero-download FFmpeg | `studio_isolation` 48 kHz DeepFilterNet3 ONNX + wet/dry blend)."
                    },
                    "wetDryMix": {
                        "type": "number",
                        "minimum": 0.0,
                        "maximum": 1.0,
                        "description": "Wet/dry blend (`0.0..=1.0`, default `0.75`) for `studio_isolation` cached wet stem."
                    },
                    "noiseReduction": { "type": "number" },
                    "voiceIsolation": { "type": "boolean" },
                    "deesserIntensity": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "targetLufs": { "type": "number" },
                    "truePeakDbtp": { "type": "number" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_music_track".into(),
            description: "Attach or update an A3 background music track with automatic speech-envelope ducking and fades (provide either `assetPath` or bundled CC0 `libraryId`, e.g. `music.minimal_tech_pulse_01`).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "assetPath": { "type": "string" },
                    "libraryId": { "type": "string", "description": "Optional bundled CC0 music library ID (e.g. `music.minimal_tech_pulse_01`) instead of `assetPath`." },
                    "baseGainDb": { "type": "number" },
                    "duckingDb": { "type": "number" },
                    "fadeInMs": { "type": "integer" },
                    "fadeOutMs": { "type": "integer" },
                    "loopToFit": { "type": "boolean" },
                    "muted": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_audio_library".into(),
            description: "List built-in CC0/royalty-free background music loops and transition/editorial Sound Effects (SFX) tracks. Filter by `kind` (`music` | `sfx`) and optional `category` (e.g. `Transitions`, `Camera & Flash`, `Impacts & Risers`, `Text & UI`, `Mechanical`, `Sci-Fi & Tech`, `Accents & Glints`, `Retro & Game`).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "description": "music | sfx" },
                    "category": { "type": "string", "description": "Optional subcategory filter (case-insensitive substring match)" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_audio_clips".into(),
            description: "List all A2 background music and SFX clips placed on the project timeline.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_audio_clip".into(),
            description: "Add a royalty-free library track (libraryId) or custom audio file (assetPath) onto the A2 timeline audio track.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "libraryId": { "type": "string" },
                    "assetPath": { "type": "string" },
                    "title": { "type": "string" },
                    "kind": { "type": "string", "description": "music | sfx" },
                    "clock": { "type": "string", "enum": ["edited", "source"] },
                    "sourceId": { "type": "string" },
                    "startMs": { "type": "number" },
                    "endMs": { "type": "number" },
                    "sourceOffsetMs": { "type": "integer" },
                    "gainDb": { "type": "number" },
                    "duckingDb": { "type": "number" },
                    "fadeInMs": { "type": "integer" },
                    "fadeOutMs": { "type": "integer" },
                    "loopToFit": { "type": "boolean" },
                    "muted": { "type": "boolean" },
                    "anchor": audio_clip_anchor_schema(),
                    "syncPointMs": { "type": "number", "minimum": 0.0, "description": "Optional perceptual hit offset (`sync.at` in ms; auto-populated for bundled studio SFX)." },
                    "userNudgeMs": { "type": "number", "description": "Optional manual fine offset from anchor (ms)." },
                    "rate": { "type": "number", "minimum": 0.5, "maximum": 2.0, "description": "Playback rate-stretch (`0.5..=2.0`, default `1.0`)." },
                    "underVoiceoverDb": { "type": "number", "minimum": -30.0, "maximum": 0.0, "description": "Per-SFX dialogue masking attenuation when overlapping V1 speech (auto-populated for bundled studio SFX)." },
                    "crossfadePrevMs": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Crossfade duration (ms) with preceding music clip or loop wrap (`acrossfade`)." },
                    "effectPreset": {
                        "type": "string",
                        "enum": ["none", "low_pass_muffle", "phone_bandpass", "throw_echo", "sub_boost"]
                    },
                    "orphanPolicy": {
                        "type": "string",
                        "enum": ["auto_hide", "detach_to_absolute"]
                    },
                    "proceduralRecipe": {
                        "type": "object",
                        "description": "Optional deterministic pure-Rust procedural SFX synthesis recipe (`CRE-14`, `durationMs` <= 15000)."
                    },
                    "label": { "type": "string", "maxLength": 120 },
                    "endMode": { "type": "string", "enum": ["fade", "musical_sting"], "description": "Music ending behavior: `fade` (default) or `musical_sting` (beat-aligned cadence bar + tonic chord resolution)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_audio_clip".into(),
            description: "Update timing, declarative anchor (or null to unanchor), volume gain, speech ducking, fades, looping, mute, endMode, or label on an A2 timeline audio clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "libraryId": {
                        "type": "string",
                        "maxLength": 160,
                        "description": "Optional bundled music (`music.*`), studio SFX (`sfx.*`), or procedural preset (`proc.*`) ID to swap onto this clip in place."
                    },
                    "assetPath": {
                        "type": "string",
                        "maxLength": 4096,
                        "description": "Optional sandbox-validated local audio file path (`.m4a`, `.mp3`, `.flac`, `.wav`, `.ogg`) to swap onto this clip."
                    },
                    "title": { "type": "string", "maxLength": 160 },
                    "clock": { "type": "string", "enum": ["edited", "source"] },
                    "sourceId": { "type": "string" },
                    "startMs": { "type": "number" },
                    "endMs": { "type": "number" },
                    "sourceOffsetMs": { "type": "integer" },
                    "gainDb": { "type": "number" },
                    "duckingDb": { "type": "number" },
                    "fadeInMs": { "type": "integer" },
                    "fadeOutMs": { "type": "integer" },
                    "loopToFit": { "type": "boolean" },
                    "muted": { "type": "boolean" },
                    "label": { "type": "string", "maxLength": 120 },
                    "endMode": { "type": "string", "enum": ["fade", "musical_sting"] },
                    "syncPointMs": { "type": "number", "minimum": 0.0 },
                    "userNudgeMs": { "type": "number" },
                    "rate": { "type": "number", "minimum": 0.5, "maximum": 2.0 },
                    "underVoiceoverDb": { "type": ["number", "null"] },
                    "crossfadePrevMs": { "type": "integer", "minimum": 0, "maximum": 10000 },
                    "effectPreset": {
                        "type": "string",
                        "enum": ["none", "low_pass_muffle", "phone_bandpass", "throw_echo", "sub_boost"]
                    },
                    "orphanPolicy": {
                        "type": "string",
                        "enum": ["auto_hide", "detach_to_absolute"]
                    },
                    "proceduralRecipe": {
                        "type": ["object", "null"],
                        "description": "Optional procedural SFX synthesis recipe update (or `null` to clear)."
                    },
                    "anchor": {
                        "type": ["object", "null"],
                        "description": "Optional declarative anchor (`seam` | `source_time` | `animation` | `spoken_word` | `visual_element` | `music_beat`), or `null` to clear anchor back to static startMs/endMs."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_audio_clip".into(),
            description: "Remove an A2 audio clip from the timeline by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "synthesize_procedural_sfx".into(),
            description: "List built-in CC0 procedural SFX presets (`action: \"list_presets\"`) or deterministically synthesize a pure-Rust 48 kHz procedural riser, counter roll, or UI sound (`action: \"synthesize\"`, `< 10 ms`, `blake3` `.flac` cache) and optionally place it onto the A2 timeline (`placeOnTimeline: true`).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list_presets", "synthesize"],
                        "description": "Defaults to `synthesize`."
                    },
                    "presetId": {
                        "type": "string",
                        "description": "Built-in CC0 preset (`proc.riser_filtered_noise` | `proc.ui_pentatonic_tick` | `proc.counter_roll` | `proc.sub_drop` | `proc.whoosh_sweep` | `proc.chime_c_maj`)."
                    },
                    "durationMs": { "type": "integer", "minimum": 20, "maximum": 15000 },
                    "seed": { "type": "integer", "minimum": 0 },
                    "recipe": { "type": "object", "description": "Custom `ProceduralSfxRecipe` object (`durationMs` <= 15000, `layers` 1..=8)." },
                    "placeOnTimeline": { "type": "boolean", "description": "When `true`, adds the synthesized clip directly onto the A2 SFX track." },
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "label": { "type": "string", "maxLength": 120 },
                    "startMs": { "type": "integer", "minimum": 0 },
                    "gainDb": { "type": "number" },
                    "underVoiceoverDb": { "type": "number", "minimum": -30.0, "maximum": 0.0 },
                    "anchor": audio_clip_anchor_schema()
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "manage_creative_packs".into(),
            description: "Inspect (`action: \"list\"`) or install (`action: \"install\"`) SHA-256-verified creative & local AI packs (`pack.ai_dfn3_48k`, `pack.fonts_cjk`, `pack.music_expanded_vol1`) from Ugli's compiled manifest.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "install"]
                    },
                    "packId": {
                        "type": "string",
                        "enum": ["pack.ai_dfn3_48k", "pack.fonts_cjk", "pack.music_expanded_vol1"]
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "clear_music_track".into(),
            description: "Remove the A3 background music track from the project.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_transition_presets".into(),
            description: "List built-in clip-to-clip transition presets (Cross Dissolve, Dip to Black, Slide Left/Right, Wipe Left, Zoom In, Smooth Blur).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_transitions".into(),
            description: "List every playable clip seam (both cut seams and blade-split seams from `split_clip`), their `seamKind`, source boundaries, requested/clamped effective durations, exact post-`xfade` offsets, and `renderedDurationMs`.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_transition".into(),
            description: "Insert or update a clip-to-clip transition at a 0-based playable seam index (including both cut seams and `split_clip` blade-split seams; pass kind=`none` to remove; omit kind/durationMs/audioLeadInMs to inherit Editing DNA defaults).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["seamIndex"],
                "properties": {
                    "seamIndex": { "type": "integer", "minimum": 0 },
                    "kind": { "type": "string", "description": "cross_dissolve | dip_to_black | dip_to_white | slide_left | slide_right | wipe_left | zoom_in | smooth_blur | circle_open | radial | smooth_up | auto | none" },
                    "durationMs": { "type": "integer", "minimum": 150, "maximum": 1500 },
                    "label": { "type": "string", "maxLength": 120 },
                    "audioLeadInMs": { "type": "integer", "minimum": 0, "maximum": 2000, "description": "Optional J-cut: incoming clip audio starts early under outgoing video (ms)." },
                    "audioTrailMs": { "type": "integer", "minimum": 0, "maximum": 2000, "description": "Optional L-cut: outgoing clip audio continues under incoming video (ms)." },
                    "stingerOverlayPath": { "type": "string", "description": "Optional straight-alpha stinger overlay (.mov/.webm/.png) centered on the seam timestamp." },
                    "pairedSfxId": { "type": "string", "description": "Optional synced CC0 whoosh/transition SFX catalog ID paired to the seam (e.g. sfx.whoosh.fast_hard)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_transition".into(),
            description: "Remove a clip-to-clip transition by seamIndex or id.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "seamIndex": { "type": "integer", "minimum": 0 },
                    "id": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "apply_transition_to_all".into(),
            description: "Apply one transition preset across every clip seam on the timeline (or `none` to clear all transitions).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": { "type": "string" },
                    "durationMs": { "type": "integer", "minimum": 150, "maximum": 1500 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_filter_presets".into(),
            description: "List built-in pre-configured visual filter presets (Clean Studio, Warm Film, Cinema Teal, Vibrant Pop, B&W Contrast, etc.).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "apply_filter_preset".into(),
            description: "Apply a built-in visual filter preset (or `none` to reset; omit presetId/intensity to inherit Editing DNA defaults) to one video clip or all clips on the timeline.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "presetId": { "type": "string", "description": "Preset ID from list_filter_presets, `auto` (use Editing DNA default), or `none` to clear." },
                    "scope": { "type": "string", "enum": ["single", "all"], "description": "Apply to one clip (`single`) or every clip on the timeline (`all`)." },
                    "sourceId": { "type": "string", "description": "Target source UUID when scope is `single` (defaults to first clip)." },
                    "intensity": { "type": "number", "minimum": 0, "maximum": 1 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "clear_clip_filter".into(),
            description: "Clear visual filter / color grade from one clip or all clips.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "all": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_clip_filters".into(),
            description: "Apply camera-scoped color grading (exposure, contrast, saturation, warmth, tint) and optional .cube 3D LUT to a clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "scope": { "type": "string", "description": "camera_only | all_tracks" },
                    "exposure": { "type": "number" },
                    "contrast": { "type": "number" },
                    "saturation": { "type": "number" },
                    "temperatureK": { "type": "number" },
                    "tint": { "type": "number" },
                    "lutPath": { "type": "string" },
                    "lutIntensity": { "type": "number" },
                    "portraitBackgroundBlur": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Optional non-destructive DSLR portrait background blur strength (0..1)." },
                    "dimBehindOverlay": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Optional subtle background dimming behind text/overlays (0..1)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_export_presets".into(),
            description: "List VideoToolbox hardware export presets (YouTube 4K60, Social 1080p, Shorts/Reels 9:16, 10-bit HDR 4K60) and the recommended preset for this project.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_animation_templates".into(),
            description: "List built-in and viral motion graphic templates (lower_third, step_badge, chapter_card, hook_title_card, big_stat_counter, vs_comparison_card, prompt_command_bar, social_cta_endcard) with spring & cubic-bezier easing.".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "apply_animation_template".into(),
            description: "Insert a validated, aspect-, caption-, and subject-framing-aware v2 animated graphic template (lower_third, step_badge, chapter_card, hook_title_card, big_stat_counter, vs_comparison_card, prompt_command_bar, social_cta_endcard) onto a clip range, with optional `behindSubject: true` depth layering.".into(),
            read_only: false,
            destructive: false,
            input_schema: apply_animation_template_schema(),
        },
        ToolSpec {
            name: "patch_clip_animation".into(),
            description: "Surgically patch properties on an existing ClipAnimation by `animationId` (title, label, startMs, endMs, accentColor, backdropColor, text, xOffset, yOffset, or targeted `layers` array entries) without rebuilding the entire MotionScene JSON.".into(),
            read_only: false,
            destructive: false,
            input_schema: patch_clip_animation_schema(),
        },
        ToolSpec {
            name: "add_freeze_frame".into(),
            description: "Insert a non-destructive freeze-frame hold (`inline` at `atMs` or appended at `end`) that holds the exact video frame with silent primary audio while A2 music, SFX, and MotionScene animations continue playing.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["atMs", "durationMs"],
                "properties": {
                    "id": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "atMs": { "type": "integer", "minimum": 0, "description": "Source timestamp (ms) of the video frame to hold." },
                    "durationMs": { "type": "integer", "minimum": 200, "maximum": 15000 },
                    "position": { "type": "string", "enum": ["inline", "end"], "description": "Where to place the hold (`inline` or `end`, default `inline`)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_freeze_frame".into(),
            description: "Update timing, duration, or position on an existing non-destructive freeze-frame hold.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "atMs": { "type": "integer", "minimum": 0 },
                    "durationMs": { "type": "integer", "minimum": 200, "maximum": 15000 },
                    "position": { "type": "string", "enum": ["inline", "end"] }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_freeze_frame".into(),
            description: "Remove a freeze-frame hold from the project by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string" } },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_slate_clip".into(),
            description: "Insert a native solid/gradient branded intro or outro slate clip (Obsidian `#141416` + Pulp `#FF5500` defaults) playable on the main timeline and transitionable via `set_transition`.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["position", "durationMs"],
                "properties": {
                    "id": { "type": "string" },
                    "position": { "type": "string", "enum": ["start", "end"] },
                    "durationMs": { "type": "integer", "minimum": 300, "maximum": 30000 },
                    "backgroundHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                    "gradientEndHex": { "type": ["string", "null"], "pattern": "^#[0-9a-fA-F]{6}$" },
                    "title": { "type": ["string", "null"] },
                    "subtitle": { "type": ["string", "null"] },
                    "accentHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "update_slate_clip".into(),
            description: "Update position, duration, colors, or title/subtitle copy on a branded slate clip.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "position": { "type": "string", "enum": ["start", "end"] },
                    "durationMs": { "type": "integer", "minimum": 300, "maximum": 30000 },
                    "backgroundHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
                    "gradientEndHex": { "type": ["string", "null"], "pattern": "^#[0-9a-fA-F]{6}$" },
                    "title": { "type": ["string", "null"] },
                    "subtitle": { "type": ["string", "null"] },
                    "accentHex": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_slate_clip".into(),
            description: "Remove a branded slate clip from the project by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string" } },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "import_media".into(),
            description: "Import a local video (MP4/MOV/M4V/WEBM/MKV), audio (WAV/MP3/M4A/AAC/FLAC/OGG), image (PNG/JPG/WEBP), custom brand font (TTF/OTF/TTC), SVG, or Lottie (.json/.lottie) into the project (`primary` probes and appends a V1 timeline source; `broll`, `overlay`, `audio`, `music`, `sfx`, `image`, `font`, `svg`, `lottie`, or `vector` validates and registers a reusable mediaId).".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Absolute local file path of a supported video, audio, image, font, SVG, or Lottie asset." },
                    "role": { "type": "string", "enum": ["primary", "broll", "overlay", "audio", "music", "sfx", "image", "font", "svg", "lottie", "vector"], "description": "Asset role (default `broll`)." },
                    "label": { "type": "string", "maxLength": 120 },
                    "normalizeSequence": { "type": "boolean", "description": "Materialize single-clock SequenceInstances when adding a primary clip." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "add_broll_cutaway".into(),
            description: "Insert a non-destructive B-roll or device-framed mockup cutaway (`fullscreen`, `floating_card`, or `split_top_bottom` with `none`, `rounded_shadow`, `macos_window`, or `phone_mockup` chrome and optional `kenBurns` motion) on V2/V3 while keeping primary V1 voiceover continuous underneath.".into(),
            read_only: false,
            destructive: false,
            input_schema: add_broll_cutaway_schema(),
        },
        ToolSpec {
            name: "set_clip_speed".into(),
            description: "Apply a non-destructive speed ramp (`rate: 0.5..=8.0`, `audioMode: mute | pitch_preserved`, optional `rampMs`) on a source interval, automatically updating `renderedDurationMs`, transitions, and downstream anchored SFX.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["startMs", "endMs", "rate"],
                "properties": {
                    "id": { "type": "string" },
                    "sourceId": { "type": "string" },
                    "startMs": { "type": "integer", "minimum": 0 },
                    "endMs": { "type": "integer", "minimum": 1 },
                    "rate": { "type": "number", "minimum": 0.5, "maximum": 8.0 },
                    "audioMode": { "type": "string", "enum": ["mute", "pitch_preserved"] },
                    "rampMs": { "type": "integer", "minimum": 0, "maximum": 2000 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "delete_clip_speed".into(),
            description: "Remove a non-destructive speed ramp segment by ID.".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string" } },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "list_clip_transforms".into(),
            description: "List active freeform V1 clip spatial & opacity transforms (`scale`, `x`, `y`, `rotationDegrees`, `opacity`).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "set_clip_transform".into(),
            description: "Set or patch freeform V1 clip spatial & opacity transform (`scale: 0.1..=4.0`, `x: -1.0..=1.0`, `y: -1.0..=1.0`, `rotationDegrees: -180..=180`, `opacity: 0.0..=1.0`) for a primary source or sequence instance.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "instanceId": { "type": "string" },
                    "scale": { "type": "number", "minimum": 0.1, "maximum": 4.0 },
                    "x": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
                    "y": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
                    "rotationDegrees": { "type": "number", "minimum": -180.0, "maximum": 180.0 },
                    "opacity": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "reset_clip_transform".into(),
            description: "Reset freeform V1 clip transform back to identity (`scale=1.0, x=0, y=0, rotationDegrees=0, opacity=1.0`).".into(),
            read_only: false,
            destructive: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sourceId": { "type": "string" },
                    "instanceId": { "type": "string" }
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
) -> ToolResult<ToolOutcome> {
    execute_with_context(
        doc,
        current_revision,
        name,
        args,
        &super::ToolContext::default(),
    )
}

pub fn execute_with_context(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "list_media_overlays" => list_media_overlays(doc, current_revision, args),
        "add_media_overlay" => add_media_overlay(doc, current_revision, args, ctx),
        "update_media_overlay" => update_media_overlay(doc, current_revision, args),
        "delete_media_overlay" => delete_media_overlay(doc, current_revision, args),
        "list_masks" => list_masks(doc, current_revision, args),
        "add_mask" => add_mask(doc, current_revision, args),
        "update_mask" => update_mask(doc, current_revision, args),
        "delete_mask" => delete_mask(doc, current_revision, args),
        "get_voice_polish" => get_voice_polish(doc, current_revision),
        "set_voice_polish" => set_voice_polish(doc, current_revision, args),
        "set_music_track" => set_music_track(doc, current_revision, args),
        "clear_music_track" => clear_music_track(doc, current_revision),
        "list_audio_library" => list_audio_library(current_revision, args),
        "list_audio_clips" => list_audio_clips(doc, current_revision),
        "add_audio_clip" => add_audio_clip(doc, current_revision, args, ctx),
        "update_audio_clip" => update_audio_clip(doc, current_revision, args, ctx),
        "delete_audio_clip" => delete_audio_clip(doc, current_revision, args),
        "synthesize_procedural_sfx" => {
            synthesize_procedural_sfx_tool(doc, current_revision, args, ctx)
        }
        "manage_creative_packs" => manage_creative_packs_tool(current_revision, args),
        "list_transition_presets" => list_transition_presets(current_revision),
        "list_transitions" => list_transitions(doc, current_revision),
        "set_transition" => set_transition(doc, current_revision, args, ctx),
        "delete_transition" => delete_transition(doc, current_revision, args),
        "apply_transition_to_all" => apply_transition_to_all(doc, current_revision, args),
        "list_filter_presets" => list_filter_presets(current_revision),
        "apply_filter_preset" => apply_filter_preset(doc, current_revision, args),
        "clear_clip_filter" => clear_clip_filter(doc, current_revision, args),
        "set_clip_filters" => set_clip_filters(doc, current_revision, args),
        "list_export_presets" => list_export_presets(doc, current_revision),
        "list_animation_templates" => list_animation_templates(current_revision),
        "apply_animation_template" => apply_animation_template(doc, current_revision, args, ctx),
        "patch_clip_animation" => patch_clip_animation(doc, current_revision, args),
        "import_media" => import_media(doc, current_revision, args, ctx),
        "add_broll_cutaway" => add_broll_cutaway(doc, current_revision, args),
        "set_clip_speed" => set_clip_speed(doc, current_revision, args),
        "delete_clip_speed" => delete_clip_speed(doc, current_revision, args),
        "list_clip_transforms" => list_clip_transforms(doc, current_revision, args),
        "set_clip_transform" => set_clip_transform(doc, current_revision, args),
        "reset_clip_transform" => reset_clip_transform(doc, current_revision, args),
        "add_freeze_frame" => add_freeze_frame(doc, current_revision, args),
        "update_freeze_frame" => update_freeze_frame(doc, current_revision, args),
        "delete_freeze_frame" => delete_freeze_frame(doc, current_revision, args),
        "add_slate_clip" => add_slate_clip(doc, current_revision, args),
        "update_slate_clip" => update_slate_clip(doc, current_revision, args),
        "delete_slate_clip" => delete_slate_clip(doc, current_revision, args),
        _ => Err(ToolError::not_found(format!("Unknown pro tool `{name}`"))),
    }
}

fn ms_to_flicks(ms: i64) -> i64 {
    ms.saturating_mul(FLICKS_PER_SECOND / 1000)
}

fn resolve_source_id(doc: &Document, requested: Option<&str>) -> ToolResult<String> {
    if let Some(id) = requested {
        if doc
            .project
            .sources()
            .iter()
            .any(|s| s.id.as_uuid().to_string() == id)
        {
            return Ok(id.to_string());
        }
        return Err(ToolError::not_found(format!("Unknown source `{id}`")));
    }
    doc.project
        .sources()
        .first()
        .map(|s| s.id.as_uuid().to_string())
        .ok_or_else(|| ToolError::not_found("Project has no sources"))
}

fn parse_overlay_track_index(args: &Value) -> ToolResult<Option<u8>> {
    if let Some(raw) = args["track"].as_str() {
        let idx = match raw.trim().to_ascii_uppercase().as_str() {
            "V2" | "0" => 0,
            "V3" | "1" => 1,
            other => {
                return Err(ToolError::invalid(format!(
                    "Invalid overlay track `{other}` (expected V2 or V3)"
                )));
            }
        };
        return Ok(Some(idx));
    }
    if let Some(idx) = args["trackIndex"].as_u64() {
        if idx > u64::from(crate::model::overlay::MAX_OVERLAY_TRACK_INDEX) {
            return Err(ToolError::invalid(format!(
                "Invalid overlay trackIndex `{idx}` (expected 0 for V2 or 1 for V3)"
            )));
        }
        return Ok(Some(idx as u8));
    }
    if args.get("trackIndex").is_some_and(|v| !v.is_null()) {
        return Err(ToolError::invalid(
            "Invalid overlay trackIndex (expected 0 for V2 or 1 for V3)",
        ));
    }
    Ok(None)
}

fn list_media_overlays(
    doc: &Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let filter = args["sourceId"].as_str();
    let track_filter = parse_overlay_track_index(args)?;
    let items: Vec<&MediaOverlay> = doc
        .project
        .media_overlays
        .iter()
        .filter(|o| {
            filter.is_none_or(|f| o.source_id == f)
                && track_filter.is_none_or(|t| o.track_index == t)
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "overlays": items
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn materialize_catalog_overlay_asset(
    asset_id: &str,
    color_hex: Option<&str>,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<(String, u64)> {
    use crate::captions::depth_hero::{
        LottieAlphaContainer, builtin_lottie_sticker_json, ensure_cached_lottie_alpha_clip,
    };
    use crate::render::lottie_svg::{render_lottie_frame_rgba, render_svg_rgba};

    let cache_root = ctx
        .cache_root
        .map(std::path::Path::to_path_buf)
        .or_else(super::default_cache_root)
        .unwrap_or_else(std::env::temp_dir);
    let trimmed = asset_id.trim();

    if let Some(lottie_json) = builtin_lottie_sticker_json(trimmed) {
        if let Ok(media_tools) = super::delivery::locate_media_tools(ctx)
            && let Ok(cached) = ensure_cached_lottie_alpha_clip(
                lottie_json,
                LottieAlphaContainer::WebmVp9,
                Some(512),
                Some(512),
                Some(30),
                &cache_root,
                &media_tools.ffmpeg,
            )
        {
            return Ok((
                cached.clip_path.to_string_lossy().into_owned(),
                u64::from(cached.duration_ms),
            ));
        }
        // Pure-Rust PNG fallback when FFmpeg is absent (e.g. isolated unit tests).
        let frame = render_lottie_frame_rgba(lottie_json, 0.5, Some(512), Some(512))
            .map_err(ToolError::internal)?;
        let out_dir = cache_root.join("sticker_png_fallback");
        std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::internal(e.to_string()))?;
        let safe_slug: String = trimmed
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let out_path = out_dir.join(format!("{safe_slug}.png"));
        let img = image::RgbaImage::from_raw(frame.width, frame.height, frame.straight_rgba)
            .ok_or_else(|| ToolError::internal("Failed creating sticker RGBA image."))?;
        img.save(&out_path)
            .map_err(|e| ToolError::internal(format!("Failed saving sticker PNG: {e}")))?;
        return Ok((out_path.to_string_lossy().into_owned(), 1500));
    }

    if trimmed.starts_with("icon.") || !trimmed.contains('.') {
        let lookup_id = if trimmed.starts_with("icon.") {
            trimmed.to_owned()
        } else {
            format!("icon.{trimmed}")
        };
        if let Ok(cat) = crate::catalog::CreativeCatalog::open_in_memory_seeded(ctx.resources)
            && let Ok(Some(rec)) = cat.0.get_asset(&lookup_id)
            && let crate::catalog::schema::CreativeTypeMeta::Icon {
                view_box, svg_body, ..
            } = rec.type_meta
        {
            let stroke = color_hex
                .map(str::trim)
                .filter(|s| {
                    s.starts_with('#')
                        && s.len() == 7
                        && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                })
                .unwrap_or("#FFFFFF");
            let full_svg = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view_box}\" width=\"512\" height=\"512\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2.2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{svg_body}</svg>"
            );
            let frame =
                render_svg_rgba(&full_svg, Some(512), Some(512)).map_err(ToolError::internal)?;
            let out_dir = cache_root.join("catalog_icons");
            std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::internal(e.to_string()))?;
            let hash = &blake3::hash(format!("{lookup_id}:{stroke}").as_bytes()).to_hex()[..16];
            let out_path = out_dir.join(format!("icon_{hash}.png"));
            if !out_path.is_file() {
                let img =
                    image::RgbaImage::from_raw(frame.width, frame.height, frame.straight_rgba)
                        .ok_or_else(|| ToolError::internal("Failed creating icon RGBA image."))?;
                img.save(&out_path)
                    .map_err(|e| ToolError::internal(format!("Failed saving icon PNG: {e}")))?;
            }
            return Ok((out_path.to_string_lossy().into_owned(), 2000));
        }
    }

    Err(ToolError::not_found(format!(
        "Unknown overlay `assetId` `{trimmed}`. Supported stickers: `sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`, or `icon.<slug>` from `get_catalog(assetType: \"icon\")`."
    )))
}

fn add_media_overlay(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let catalog_asset_id = args["assetId"]
        .as_str()
        .or_else(|| args["stickerId"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_catalog_sticker_or_icon = catalog_asset_id.is_some();
    let track_index =
        parse_overlay_track_index(args)?.unwrap_or(if is_catalog_sticker_or_icon { 1 } else { 0 });
    let default_kind = if is_catalog_sticker_or_icon {
        "floating_card"
    } else {
        "cutaway"
    };
    let kind = match args["kind"].as_str().unwrap_or(default_kind) {
        "cutaway" => OverlayKind::Cutaway,
        "floating_card" | "sticker" | "icon" => OverlayKind::FloatingCard,
        other => {
            return Err(ToolError::invalid(format!(
                "Invalid overlay `kind` `{other}` (expected `cutaway` or `floating_card`)."
            )));
        }
    };
    let (def_x, def_y, def_w, def_h, def_r) = if is_catalog_sticker_or_icon {
        (0.37, 0.22, 0.26, 0.26, 0.0)
    } else {
        match kind {
            OverlayKind::Cutaway => (0.0, 0.0, 1.0, 1.0, 0.0),
            OverlayKind::FloatingCard => (0.12, 0.12, 0.76, 0.76, 0.04),
        }
    };
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("ovl-{}", Uuid::now_v7()));
    let (raw_asset_path, default_end_dur_ms) = if let Some(cid) = catalog_asset_id {
        let (mat_path, mat_dur_ms) =
            materialize_catalog_overlay_asset(cid, args["colorHex"].as_str(), ctx)?;
        (mat_path, mat_dur_ms as i64)
    } else {
        let p = args["assetPath"].as_str().unwrap_or("").trim().to_string();
        if !p.is_empty() {
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(&p)
                .map_err(ToolError::from)?;
        }
        (p, 0)
    };
    let req_start_ms = args["startMs"]
        .as_f64()
        .map(|v| v.round() as i64)
        .unwrap_or(0);
    let req_end_ms = if let Some(end) = args["endMs"].as_f64() {
        end.round() as i64
    } else if default_end_dur_ms > 0 {
        req_start_ms.saturating_add(default_end_dur_ms)
    } else if args.get("anchor").is_some_and(|value| !value.is_null()) {
        req_start_ms.saturating_add(3000)
    } else {
        return Err(ToolError::invalid(
            "Missing required `endMs` for `add_media_overlay`.",
        ));
    };
    let overlay = MediaOverlay {
        instance_id: None,
        id: id.clone(),
        source_id,
        asset_path: raw_asset_path,
        kind,
        start_flicks: ms_to_flicks(req_start_ms),
        end_flicks: ms_to_flicks(req_end_ms),
        track_index,
        source_offset_flicks: ms_to_flicks(
            args["sourceOffsetMs"]
                .as_f64()
                .map(|v| v.round() as i64)
                .unwrap_or(0),
        ),
        x: args["x"].as_f64().unwrap_or(def_x),
        y: args["y"].as_f64().unwrap_or(def_y),
        width: args["width"].as_f64().unwrap_or(def_w),
        height: args["height"].as_f64().unwrap_or(def_h),
        corner_radius: args["cornerRadius"].as_f64().unwrap_or(def_r),
        shadow_opacity: args["shadowOpacity"]
            .as_f64()
            .unwrap_or(if is_catalog_sticker_or_icon {
                0.0
            } else if kind == OverlayKind::FloatingCard {
                0.35
            } else {
                0.0
            }),
        opacity: args["opacity"].as_f64().unwrap_or(1.0),
        fade_ms: args["fadeMs"]
            .as_u64()
            .unwrap_or(if is_catalog_sticker_or_icon { 80 } else { 200 }) as u32,
        mute_overlay_audio: args["muteOverlayAudio"].as_bool().unwrap_or(true),
        cutaway_mode: crate::model::overlay::CutawayMode::Overlay,
        frame_style: crate::model::overlay::OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject: args["behindSubject"].as_bool().unwrap_or(false),
        graphic_asset_id: args["graphicAssetId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        anchor: if args.get("anchor").is_some_and(|v| !v.is_null()) {
            serde_json::from_value(args["anchor"].clone())
                .map_err(|e| ToolError::invalid(format!("Invalid overlay `anchor`: {e}")))?
        } else {
            crate::model::overlay::GraphicAnchor::default()
        },
        scale: args["scale"].as_f64().unwrap_or(1.0),
        rotation_deg: args["rotationDeg"].as_f64().unwrap_or(0.0),
        source_in_ms: args["sourceInMs"].as_u64().unwrap_or(0),
        source_out_ms: args["sourceOutMs"].as_u64(),
        z_index: args["zIndex"].as_i64().unwrap_or(0) as i32,
    };

    let mut working = doc.clone();
    if working.project.media_overlays.len() >= MAX_MEDIA_OVERLAYS {
        return Err(ToolError::conflict("Maximum media overlays reached"));
    }
    working.project.media_overlays.push(overlay.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "overlay": overlay
        }),
        mutated: true,
        undo_label: if track_index == 1 {
            "Add V3 video overlay".into()
        } else {
            "Add V2 video overlay".into()
        },
    })
}

fn update_media_overlay(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing overlay `id`"))?;
    let next_track = parse_overlay_track_index(args)?;
    let mut working = doc.clone();
    let Some(ovl) = working
        .project
        .media_overlays
        .iter_mut()
        .find(|o| o.id == id)
    else {
        return Err(ToolError::not_found(format!("Overlay `{id}` not found")));
    };
    if let Some(t) = next_track {
        ovl.track_index = t;
    }
    if let Some(v) = args["startMs"].as_f64() {
        ovl.start_flicks = ms_to_flicks(v.round() as i64);
    }
    if let Some(v) = args["endMs"].as_f64() {
        ovl.end_flicks = ms_to_flicks(v.round() as i64);
    }
    if let Some(v) = args["sourceOffsetMs"].as_f64() {
        ovl.source_offset_flicks = ms_to_flicks(v.round() as i64);
    }
    if let Some(v) = args["x"].as_f64() {
        ovl.x = v;
    }
    if let Some(v) = args["y"].as_f64() {
        ovl.y = v;
    }
    if let Some(v) = args["width"].as_f64() {
        ovl.width = v;
    }
    if let Some(v) = args["height"].as_f64() {
        ovl.height = v;
    }
    if let Some(v) = args["cornerRadius"].as_f64() {
        ovl.corner_radius = v;
    }
    if let Some(v) = args["shadowOpacity"].as_f64() {
        ovl.shadow_opacity = v;
    }
    if let Some(v) = args["opacity"].as_f64() {
        ovl.opacity = v;
    }
    if let Some(v) = args["fadeMs"].as_u64() {
        ovl.fade_ms = v as u32;
    }
    if let Some(v) = args["muteOverlayAudio"].as_bool() {
        ovl.mute_overlay_audio = v;
    }
    if let Some(v) = args["behindSubject"].as_bool() {
        ovl.behind_subject = v;
    }
    if let Some(v) = args["graphicAssetId"].as_str() {
        ovl.graphic_asset_id = (!v.trim().is_empty()).then(|| v.trim().to_owned());
    }
    if let Some(anch_val) = args.get("anchor")
        && !anch_val.is_null()
    {
        ovl.anchor = serde_json::from_value(anch_val.clone())
            .map_err(|e| ToolError::invalid(format!("Invalid overlay `anchor`: {e}")))?;
    }
    if let Some(v) = args["scale"].as_f64() {
        ovl.scale = v;
    }
    if let Some(v) = args["rotationDeg"].as_f64() {
        ovl.rotation_deg = v;
    }
    if let Some(v) = args["sourceInMs"].as_u64() {
        ovl.source_in_ms = v;
    }
    if let Some(out_val) = args.get("sourceOutMs") {
        ovl.source_out_ms =
            if out_val.is_null() {
                None
            } else {
                Some(out_val.as_u64().ok_or_else(|| {
                    ToolError::invalid("sourceOutMs must be integer >= 1 or null")
                })?)
            };
    }
    if let Some(v) = args["zIndex"].as_i64() {
        ovl.z_index = v as i32;
    }
    let updated = ovl.clone();
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "overlay": updated
        }),
        mutated: true,
        undo_label: "Update video overlay".into(),
    })
}

fn delete_media_overlay(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing overlay `id`"))?;
    let mut working = doc.clone();
    let before = working.project.media_overlays.len();
    working.project.media_overlays.retain(|o| o.id != id);
    if working.project.media_overlays.len() == before {
        return Err(ToolError::not_found(format!("Overlay `{id}` not found")));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id
        }),
        mutated: true,
        undo_label: "Remove B-roll overlay".into(),
    })
}

fn parse_mask_effect(raw: &str) -> ToolResult<MaskEffect> {
    match raw {
        "blur" => Ok(MaskEffect::Blur),
        "pixelate" => Ok(MaskEffect::Pixelate),
        "spotlight" => Ok(MaskEffect::Spotlight),
        other => Err(ToolError::invalid(format!("Invalid mask effect `{other}`"))),
    }
}

fn list_masks(doc: &Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let filter = args["sourceId"].as_str();
    let items: Vec<&RedactionMask> = doc
        .project
        .redaction_masks
        .iter()
        .filter(|m| filter.is_none_or(|f| m.source_id == f))
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "masks": items
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn add_mask(doc: &mut Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let effect = parse_mask_effect(args["effect"].as_str().unwrap_or("blur"))?;
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("mask-{}", Uuid::now_v7()));
    let mask = RedactionMask {
        id,
        source_id,
        effect,
        start_flicks: ms_to_flicks(args["startMs"].as_i64().unwrap_or(0)),
        end_flicks: ms_to_flicks(args["endMs"].as_i64().unwrap_or(0)),
        x: args["x"].as_f64().unwrap_or(0.1),
        y: args["y"].as_f64().unwrap_or(0.1),
        width: args["width"].as_f64().unwrap_or(0.2),
        height: args["height"].as_f64().unwrap_or(0.1),
        corner_radius: args["cornerRadius"].as_f64().unwrap_or(0.08),
        strength: args["strength"].as_f64().unwrap_or(20.0),
        dim_opacity: args["dimOpacity"].as_f64().unwrap_or(0.65),
    };
    let mut working = doc.clone();
    if working.project.redaction_masks.len() >= MAX_REDACTION_MASKS {
        return Err(ToolError::conflict("Maximum redaction masks reached"));
    }
    working.project.redaction_masks.push(mask.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "mask": mask
        }),
        mutated: true,
        undo_label: match effect {
            MaskEffect::Blur => "Add blur mask".into(),
            MaskEffect::Pixelate => "Add pixelate mask".into(),
            MaskEffect::Spotlight => "Add spotlight highlight".into(),
        },
    })
}

fn update_mask(doc: &mut Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing mask `id`"))?;
    let mut working = doc.clone();
    let Some(mask) = working
        .project
        .redaction_masks
        .iter_mut()
        .find(|m| m.id == id)
    else {
        return Err(ToolError::not_found(format!("Mask `{id}` not found")));
    };
    if let Some(raw) = args["effect"].as_str() {
        mask.effect = parse_mask_effect(raw)?;
    }
    if let Some(v) = args["startMs"].as_i64() {
        mask.start_flicks = ms_to_flicks(v);
    }
    if let Some(v) = args["endMs"].as_i64() {
        mask.end_flicks = ms_to_flicks(v);
    }
    if let Some(v) = args["x"].as_f64() {
        mask.x = v;
    }
    if let Some(v) = args["y"].as_f64() {
        mask.y = v;
    }
    if let Some(v) = args["width"].as_f64() {
        mask.width = v;
    }
    if let Some(v) = args["height"].as_f64() {
        mask.height = v;
    }
    if let Some(v) = args["strength"].as_f64() {
        mask.strength = v;
    }
    if let Some(v) = args["dimOpacity"].as_f64() {
        mask.dim_opacity = v;
    }
    let updated = mask.clone();
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "mask": updated
        }),
        mutated: true,
        undo_label: "Update redaction mask".into(),
    })
}

fn delete_mask(doc: &mut Document, current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing mask `id`"))?;
    let mut working = doc.clone();
    let before = working.project.redaction_masks.len();
    working.project.redaction_masks.retain(|m| m.id != id);
    if working.project.redaction_masks.len() == before {
        return Err(ToolError::not_found(format!("Mask `{id}` not found")));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id
        }),
        mutated: true,
        undo_label: "Remove redaction mask".into(),
    })
}

fn get_voice_polish(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "voicePolish": doc.project.voice_polish,
            "ffmpegPass1Filter": doc.project.voice_polish.build_ffmpeg_filter(None)
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn set_voice_polish(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let mut working = doc.clone();
    if let Some(v) = args["enabled"].as_bool() {
        working.project.voice_polish.enabled = v;
    }
    if let Some(em_val) = args.get("enhanceMode").filter(|v| !v.is_null()) {
        let mode: crate::model::audio_mix::VoiceEnhanceMode =
            serde_json::from_value(em_val.clone()).map_err(|_| {
                ToolError::invalid(
                    "Invalid `enhanceMode` (`off`, `clean_fast`, or `studio_isolation`).",
                )
            })?;
        working.project.voice_polish.enhance_mode = mode;
        if args.get("enabled").is_none() {
            working.project.voice_polish.enabled =
                mode != crate::model::audio_mix::VoiceEnhanceMode::Off;
        }
    }
    if let Some(mix) = args.get("wetDryMix").and_then(Value::as_f64) {
        working.project.voice_polish.wet_dry_mix = mix;
    }
    if let Some(v) = args["noiseReduction"].as_f64() {
        working.project.voice_polish.noise_reduction = v;
    }
    if let Some(v) = args["voiceIsolation"].as_bool() {
        working.project.voice_polish.voice_isolation = v;
    }
    if let Some(v) = args["deesserIntensity"].as_f64() {
        working.project.voice_polish.deesser_intensity = v;
    }
    if let Some(v) = args["targetLufs"].as_f64() {
        working.project.voice_polish.target_lufs = v;
    } else if working.project.voice_polish.enabled
        && let Some(dna_lufs) = crate::memory::resolved_voice_lufs_default(&effective)
    {
        working.project.voice_polish.target_lufs = dna_lufs;
    }
    if let Some(v) = args["truePeakDbtp"].as_f64() {
        working.project.voice_polish.true_peak_dbtp = v;
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let mutated = working.project.voice_polish != doc.project.voice_polish;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "voicePolish": doc.project.voice_polish,
            "ffmpegPass1Filter": doc.project.voice_polish.build_ffmpeg_filter(None)
        }),
        mutated,
        undo_label: "Update voice polish".into(),
    })
}

fn set_music_track(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let (dna_gain, dna_duck, _) = crate::memory::resolved_music_defaults(&effective);
    let existing = doc.project.music_track.as_ref();

    let raw_asset_arg = args
        .get("assetPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_lib_arg = args
        .get("libraryId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (resolved_lib_id, resolved_music_path) = if let Some(raw_path) = raw_asset_arg {
        let matched_bundled = crate::audio::library::bundled_music_entries()
            .iter()
            .find(|m| m.file_path == std::path::Path::new(raw_path));
        if matched_bundled.is_none() {
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(raw_path)
                .map_err(ToolError::from)?;
            let candidate = std::path::Path::new(raw_path);
            if candidate.is_file() {
                crate::catalog::validators::validate_audio_import_file(candidate, None)
                    .map_err(ToolError::from)?;
            }
        }
        (
            raw_lib_arg
                .map(str::to_owned)
                .or_else(|| matched_bundled.map(|m| m.id.clone())),
            raw_path.to_owned(),
        )
    } else if let Some(lid) = raw_lib_arg {
        let entry = crate::audio::library::find_library_track(lid)
            .ok_or_else(|| ToolError::not_found(format!("Unknown music libraryId `{lid}`.")))?;
        if entry.kind != crate::audio::library::AudioClipKind::Music {
            return Err(ToolError::invalid(format!(
                "`{lid}` is an SFX asset, not a music track."
            )));
        }
        let cache = super::default_cache_root().unwrap_or_else(std::env::temp_dir);
        let resolved = crate::audio::library::resolve_library_audio_path(lid, &cache)
            .map_err(ToolError::invalid)?;
        (
            Some(lid.to_owned()),
            resolved.to_string_lossy().into_owned(),
        )
    } else if let Some(prev) = existing {
        (prev.library_id.clone(), prev.asset_path.clone())
    } else {
        return Err(ToolError::invalid(
            "Either `assetPath` or `libraryId` is required.",
        ));
    };

    let track = crate::model::audio_mix::MusicTrack {
        library_id: resolved_lib_id,
        asset_path: resolved_music_path,
        base_gain_db: args["baseGainDb"]
            .as_f64()
            .or_else(|| existing.map(|p| p.base_gain_db))
            .unwrap_or(dna_gain),
        ducking_db: args["duckingDb"]
            .as_f64()
            .or_else(|| existing.map(|p| p.ducking_db))
            .unwrap_or(dna_duck),
        fade_in_ms: args["fadeInMs"]
            .as_u64()
            .map(|v| v as u32)
            .or_else(|| existing.map(|p| p.fade_in_ms))
            .unwrap_or(1000),
        fade_out_ms: args["fadeOutMs"]
            .as_u64()
            .map(|v| v as u32)
            .or_else(|| existing.map(|p| p.fade_out_ms))
            .unwrap_or(1500),
        loop_to_fit: args["loopToFit"]
            .as_bool()
            .or_else(|| existing.map(|p| p.loop_to_fit))
            .unwrap_or(true),
        muted: args["muted"]
            .as_bool()
            .or_else(|| existing.map(|p| p.muted))
            .unwrap_or(false),
    };
    let mut working = doc.clone();
    working.project.music_track = Some(track.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "musicTrack": track
        }),
        mutated: true,
        undo_label: "Add background music".into(),
    })
}

fn clear_music_track(doc: &mut Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let mutated = doc.project.music_track.take().is_some();
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "cleared": mutated
        }),
        mutated,
        undo_label: "Remove background music".into(),
    })
}

fn list_audio_library(current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    use crate::audio::library::{AudioClipKind, builtin_audio_library};
    let filter_kind = match args["kind"].as_str() {
        None => None,
        Some("music") => Some(AudioClipKind::Music),
        Some("sfx") => Some(AudioClipKind::Sfx),
        Some(other) => return Err(ToolError::invalid(format!("Invalid audio kind `{other}`"))),
    };
    let category_filter = args["category"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut all = builtin_audio_library();
    for m in crate::audio::library::bundled_music_entries() {
        all.push(crate::audio::library::AudioLibraryTrack {
            id: m.id.clone(),
            title: m.title.clone(),
            category: m.genre.clone(),
            kind: AudioClipKind::Music,
            duration_ms: m.duration_ms,
            bpm: Some(m.bpm.round().clamp(40.0, 240.0) as u16),
            mood: m.mood.join(", "),
            license: m.license.clone(),
        });
    }
    let mut sfx_categories: Vec<String> = Vec::new();
    for t in &all {
        if t.kind == AudioClipKind::Sfx && !sfx_categories.contains(&t.category) {
            sfx_categories.push(t.category.clone());
        }
    }

    let tracks: Vec<_> = all
        .into_iter()
        .filter(|t| filter_kind.is_none_or(|k| t.kind == k))
        .filter(|t| {
            category_filter.as_ref().is_none_or(|cat| {
                t.category.to_ascii_lowercase().contains(cat)
                    || t.mood.to_ascii_lowercase().contains(cat)
                    || t.title.to_ascii_lowercase().contains(cat)
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": tracks.len(),
            "sfxCategories": sfx_categories,
            "tracks": tracks
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn serialize_resolved_audio_clip(r: &crate::model::audio_mix::ResolvedAudioClip) -> Value {
    let mut v = serde_json::to_value(&r.clip).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("resolvedStartMs".into(), json!(r.resolved_start_ms));
        obj.insert("resolvedEndMs".into(), json!(r.resolved_end_ms));
        obj.insert("resolvedStartFlicks".into(), json!(r.resolved_start_flicks));
        obj.insert("resolvedEndFlicks".into(), json!(r.resolved_end_flicks));
        obj.insert(
            "effectiveSourceOffsetFlicks".into(),
            json!(r.effective_source_offset_flicks),
        );
        if let Some(hit_ms) = r.anchor_hit_ms {
            obj.insert("anchorHitMs".into(), json!(hit_ms));
        }
        obj.insert("anchorResolved".into(), json!(r.anchor_resolved));
        obj.insert("suppressedOrphan".into(), json!(r.suppressed_orphan));
    }
    v
}

fn normalize_and_validate_audio_anchor(
    project: &crate::model::project::Project,
    words: &[crate::model::word::Word],
    anc: &mut crate::model::audio_mix::AudioClipAnchor,
) -> ToolResult<()> {
    anc.validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    match anc {
        crate::model::audio_mix::AudioClipAnchor::MusicBeat { music_clip_id, .. } => {
            let has_music = if let Some(mcid) = music_clip_id.as_deref() {
                project.audio_clips.iter().any(|c| {
                    c.id == mcid.trim() && c.kind == crate::audio::library::AudioClipKind::Music
                }) || ((mcid.trim() == "__music_track__" || mcid.trim() == "music_track")
                    && project
                        .music_track
                        .as_ref()
                        .is_some_and(|mt| !mt.muted && !mt.asset_path.trim().is_empty()))
            } else {
                project
                    .audio_clips
                    .iter()
                    .any(|c| !c.muted && c.kind == crate::audio::library::AudioClipKind::Music)
                    || project
                        .music_track
                        .as_ref()
                        .is_some_and(|mt| !mt.muted && !mt.asset_path.trim().is_empty())
            };
            if !has_music {
                return Err(ToolError::invalid(
                    "Cannot anchor audio clip to `music_beat`: project has no active music track or music clip yet. Add a music track (`set_music_track` or `add_audio_clip(kind: \"music\")`) first.",
                ));
            }
        }
        crate::model::audio_mix::AudioClipAnchor::VisualElement {
            element_id,
            element_kind,
            ..
        } => {
            let eid = element_id.trim();
            let lite_tt_uuid = if Uuid::parse_str(eid).is_ok() {
                None
            } else {
                let h = blake3::hash(format!("ugli_lite_timed_text:{eid}").as_bytes());
                let mut b = [0u8; 16];
                b.copy_from_slice(&h.as_bytes()[..16]);
                b[6] = (b[6] & 0x0F) | 0x40;
                b[8] = (b[8] & 0x3F) | 0x80;
                Some(Uuid::from_bytes(b).to_string())
            };
            if let Some(tt) = project
                .timed_texts
                .iter()
                .find(|t| t.id == eid || lite_tt_uuid.as_deref() == Some(t.id.as_str()))
            {
                *element_id = tt.id.clone();
                *element_kind = crate::model::audio_mix::VisualAnchorKind::TimedText;
            } else if let Some(ov) = project
                .media_overlays
                .iter()
                .find(|o| o.id == eid || o.graphic_asset_id.as_deref() == Some(eid))
            {
                *element_id = ov.id.clone();
                *element_kind = crate::model::audio_mix::VisualAnchorKind::MediaOverlay;
            } else if project.animations.iter().any(|a| a.stable_id() == eid) {
                *element_kind = crate::model::audio_mix::VisualAnchorKind::ClipAnimation;
            } else {
                let cue_wid = eid.strip_prefix("c-").unwrap_or(eid);
                if words.iter().any(|w| w.word_id() == cue_wid) {
                    *element_kind = crate::model::audio_mix::VisualAnchorKind::CaptionCue;
                } else {
                    return Err(ToolError::invalid(format!(
                        "Cannot anchor audio clip to `visual_element`: unknown `elementId` `{eid}` (no matching timed_text, motion graphic placement, animation, or caption cue)."
                    )));
                }
            }
        }
        crate::model::audio_mix::AudioClipAnchor::SpokenWord { word_id, .. } => {
            let wid = word_id.trim();
            if !words.iter().any(|w| w.word_id() == wid) {
                return Err(ToolError::invalid(format!(
                    "Cannot anchor audio clip to `spoken_word`: unknown `wordId` `{wid}`."
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

fn list_audio_clips(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let resolved = crate::model::audio_mix::resolve_audio_clips_with_words(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    let clips: Vec<Value> = resolved.iter().map(serialize_resolved_audio_clip).collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": clips.len(),
            "audioClips": clips
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn add_audio_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use crate::audio::library::{AudioClipKind, find_library_track, resolve_library_audio_path};
    use crate::model::audio_mix::{AudioTrackClip, MAX_AUDIO_CLIPS};

    let mut procedural_recipe: Option<crate::audio::proc_sfx::ProceduralSfxRecipe> = match args
        .get("proceduralRecipe")
    {
        Some(v) if !v.is_null() => {
            let parsed: crate::audio::proc_sfx::ProceduralSfxRecipe =
                serde_json::from_value(v.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid `proceduralRecipe`: {e}")))?;
            parsed
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            Some(parsed)
        }
        _ => None,
    };
    if procedural_recipe.is_none()
        && let Some(raw_lid) = args["libraryId"].as_str().map(str::trim)
        && raw_lid.starts_with("proc.")
    {
        procedural_recipe = crate::audio::proc_sfx::build_procedural_preset(raw_lid, None, None);
    }
    let ffmpeg_opt = super::delivery::locate_bundled_ffmpeg(ctx)
        .ok()
        .or_else(|| super::delivery::find_helper_binary(ctx, "ffmpeg"));
    let proc_cached = if let Some(ref rec) = procedural_recipe {
        let cache = ctx
            .cache_root
            .map(std::path::Path::to_path_buf)
            .or_else(super::default_cache_root)
            .unwrap_or_else(std::env::temp_dir);
        Some(
            crate::audio::proc_sfx::ensure_cached_procedural_sfx(
                rec,
                &cache,
                ffmpeg_opt.as_deref(),
            )
            .map_err(ToolError::invalid)?,
        )
    } else {
        None
    };

    let library_id = args["libraryId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let lib_entry = match &library_id {
        Some(id) => Some(
            find_library_track(id)
                .ok_or_else(|| ToolError::not_found(format!("Unknown library audio `{id}`")))?,
        ),
        None => None,
    };

    let explicit_path = args["assetPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let asset_path = if let Some(path) = explicit_path {
        let candidate = std::path::Path::new(&path);
        let is_bundled = crate::audio::library::bundled_sfx_entries()
            .iter()
            .any(|s| s.file_path == candidate)
            || crate::audio::library::bundled_music_entries()
                .iter()
                .any(|m| m.file_path == candidate);
        if !is_bundled {
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(&path)
                .map_err(ToolError::from)?;
            if candidate.is_file() {
                crate::catalog::validators::validate_audio_import_file(candidate, None)
                    .map_err(ToolError::from)?;
            }
        }
        path
    } else if let Some(ref pc) = proc_cached {
        pc.asset_path.to_string_lossy().into_owned()
    } else if let Some(entry) = &lib_entry {
        let cache = super::default_cache_root().unwrap_or_else(std::env::temp_dir);
        resolve_library_audio_path(&entry.id, &cache)
            .map_err(ToolError::internal)?
            .to_string_lossy()
            .into_owned()
    } else {
        return Err(ToolError::invalid(
            "Either `libraryId`, `assetPath`, or `proceduralRecipe` is required.",
        ));
    };

    let kind = match args["kind"].as_str() {
        Some("music") => AudioClipKind::Music,
        Some("sfx") => AudioClipKind::Sfx,
        Some(other) => return Err(ToolError::invalid(format!("Invalid audio kind `{other}`"))),
        None if procedural_recipe.is_some() => AudioClipKind::Sfx,
        None => lib_entry
            .as_ref()
            .map(|e| e.kind)
            .unwrap_or(AudioClipKind::Music),
    };

    let title = args["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| lib_entry.as_ref().map(|e| e.title.clone()))
        .unwrap_or_else(|| {
            std::path::Path::new(&asset_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Audio Track")
                .to_string()
        });

    let kept_total_flicks: i64 =
        crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
            .unwrap_or_default()
            .iter()
            .map(|k| k.range.duration().0)
            .sum();
    let project_total_flicks: i64 = doc.project.sources().iter().map(|s| s.duration.0).sum();
    let fallback_dur_ms = match kind {
        AudioClipKind::Music => {
            let target = if kept_total_flicks > 0 {
                kept_total_flicks
            } else {
                project_total_flicks
            };
            let ms = target * 1000 / FLICKS_PER_SECOND;
            if ms > 0 { ms } else { 16_000 }
        }
        AudioClipKind::Sfx => proc_cached
            .as_ref()
            .map(|pc| i64::from(pc.duration_ms))
            .or_else(|| lib_entry.as_ref().map(|e| i64::from(e.duration_ms)))
            .unwrap_or(600),
    };

    let mut anchor: Option<crate::model::audio_mix::AudioClipAnchor> = match args.get("anchor") {
        Some(val) if !val.is_null() => Some(
            serde_json::from_value(val.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid audio clip `anchor`: {e}")))?,
        ),
        _ if args.get("clock").and_then(Value::as_str) == Some("source") => {
            let sid = resolve_source_id(doc, args["sourceId"].as_str())?;
            let src_ms = args["startMs"].as_f64().unwrap_or(0.0).max(0.0);
            Some(crate::model::audio_mix::AudioClipAnchor::SourceTime {
                source_id: sid,
                source_ms: src_ms,
                offset_ms: 0,
            })
        }
        _ => None,
    };
    if let Some(ref mut anc) = anchor {
        normalize_and_validate_audio_anchor(&doc.project, &doc.words, anc)?;
    }

    let start_ms = args["startMs"]
        .as_f64()
        .map(|v| v.round() as i64)
        .unwrap_or(0)
        .max(0);
    let end_ms = args["endMs"]
        .as_f64()
        .map(|v| v.round() as i64)
        .unwrap_or_else(|| start_ms.saturating_add(fallback_dur_ms));
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("aud-{}", Uuid::now_v7()));

    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let (dna_music_gain, dna_music_duck, dna_end_mode) =
        crate::memory::resolved_music_defaults(&effective);
    let default_gain = if kind == AudioClipKind::Sfx {
        -6.0
    } else {
        dna_music_gain
    };
    let default_duck = if kind == AudioClipKind::Sfx {
        0.0
    } else {
        dna_music_duck
    };
    let default_fade = if kind == AudioClipKind::Sfx { 0 } else { 800 };

    // Auto-populate `sync_point_flicks` (`sync.at`) and `under_voiceover_db` from bundled studio SFX catalog (`CRE-04`/`CRE-06`)!
    let bundled_sfx_meta = library_id
        .as_deref()
        .and_then(crate::audio::library::find_bundled_sfx);
    let sync_point_flicks = if let Some(sync_ms) = args.get("syncPointMs").and_then(Value::as_f64) {
        ((sync_ms * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64
    } else if let Some(ref pc) = proc_cached {
        ((pc.sync_at_ms.max(0.0) * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64
    } else if let Some(sfx) = bundled_sfx_meta {
        ((sfx.sync_at_ms.max(0.0) * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64
    } else {
        0
    };
    let user_nudge_flicks = args
        .get("userNudgeMs")
        .and_then(Value::as_f64)
        .map(|ms| ((ms * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64)
        .unwrap_or(0);
    let rate = args.get("rate").and_then(Value::as_f64).unwrap_or(1.0);
    let under_voiceover_db = if let Some(vo) = args.get("underVoiceoverDb").and_then(Value::as_f64)
    {
        Some(vo)
    } else if procedural_recipe.is_some() {
        Some(crate::audio::proc_sfx::DEFAULT_PROC_SFX_UNDER_VO_DB)
    } else {
        bundled_sfx_meta.map(|sfx| sfx.under_voiceover_db)
    };
    let crossfade_prev_ms = args
        .get("crossfadePrevMs")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let effect_preset: crate::model::audio_mix::AudioEffectPreset = match args.get("effectPreset") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|_| ToolError::invalid("Invalid `effectPreset`."))?,
        _ => crate::model::audio_mix::AudioEffectPreset::None,
    };
    let orphan_policy: crate::model::audio_mix::OrphanPolicy = match args.get("orphanPolicy") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|_| ToolError::invalid("Invalid `orphanPolicy`."))?,
        _ => crate::model::audio_mix::OrphanPolicy::AutoHide,
    };

    let mut clip = AudioTrackClip {
        id: id.clone(),
        library_id,
        asset_path,
        title: title.clone(),
        kind,
        start_flicks: ms_to_flicks(start_ms),
        end_flicks: ms_to_flicks(end_ms),
        source_offset_flicks: ms_to_flicks(args["sourceOffsetMs"].as_i64().unwrap_or(0).max(0)),
        gain_db: args["gainDb"].as_f64().unwrap_or(default_gain),
        ducking_db: args["duckingDb"].as_f64().unwrap_or(default_duck),
        fade_in_ms: args["fadeInMs"].as_u64().unwrap_or(default_fade) as u32,
        fade_out_ms: args["fadeOutMs"].as_u64().unwrap_or(default_fade) as u32,
        loop_to_fit: args["loopToFit"]
            .as_bool()
            .unwrap_or(kind == AudioClipKind::Music),
        muted: args["muted"].as_bool().unwrap_or(false),
        anchor,
        label: args["label"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        end_mode: match args.get("endMode") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|_| {
                ToolError::invalid("Invalid `endMode` (`fade` or `musical_sting`).")
            })?,
            _ if kind == AudioClipKind::Music => dna_end_mode,
            _ => crate::model::audio_mix::AudioEndMode::Fade,
        },
        sync_point_flicks,
        user_nudge_flicks,
        rate,
        under_voiceover_db,
        crossfade_prev_ms,
        effect_preset,
        orphan_policy,
        procedural_recipe,
    };
    if clip.kind == AudioClipKind::Music
        && clip.end_mode == crate::model::audio_mix::AudioEndMode::MusicalSting
        && let Some(ref lid) = clip.library_id
    {
        let dur_ms = ((clip.end_flicks - clip.start_flicks) * 1000 / FLICKS_PER_SECOND)
            .clamp(1000, 300_000) as u32;
        let cache = super::default_cache_root().unwrap_or_else(std::env::temp_dir);
        if let Ok(sting_path) =
            crate::audio::library::ensure_library_wav_with_sting(lid, &cache, dur_ms)
        {
            clip.asset_path = sting_path.to_string_lossy().into_owned();
            clip.loop_to_fit = false;
            clip.fade_out_ms = 0;
        }
    }

    let mut working = doc.clone();
    if working.project.audio_clips.len() >= MAX_AUDIO_CLIPS {
        return Err(ToolError::conflict("Maximum timeline audio clips reached"));
    }
    working.project.audio_clips.push(clip.clone());
    // If an anchor was supplied and startMs was omitted, seed fallback start_flicks/end_flicks from the resolved anchor
    // while preserving the un-stretched asset duration when `rate != 1.0`.
    if clip.anchor.is_some() && args.get("startMs").is_none() {
        let base_dur = (clip.end_flicks - clip.start_flicks).max(1);
        let resolved_list = crate::model::audio_mix::resolve_audio_clips_with_words(
            &working.project,
            &working.cuts,
            &working.words,
        );
        if let Some(res) = resolved_list.iter().find(|r| r.clip.id == id)
            && let Some(slot) = working.project.audio_clips.iter_mut().find(|c| c.id == id)
        {
            slot.start_flicks = res.resolved_start_flicks;
            slot.end_flicks = res.resolved_start_flicks + base_dur;
            clip = slot.clone();
        }
    }
    working.project.audio_clips.sort_by_key(|c| c.start_flicks);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let resolved_clip = crate::model::audio_mix::resolve_audio_clips_with_words(
        &working.project,
        &working.cuts,
        &working.words,
    )
    .into_iter()
    .find(|r| r.clip.id == id)
    .map(|r| serialize_resolved_audio_clip(&r))
    .unwrap_or_else(|| json!(clip));
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "audioClip": resolved_clip
        }),
        mutated: true,
        undo_label: format!("Add audio: {title}"),
    })
}

fn update_audio_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing audio clip `id`"))?;
    let mut working = doc.clone();
    let Some(clip) = working.project.audio_clips.iter_mut().find(|c| c.id == id) else {
        return Err(ToolError::not_found(format!("Audio clip `{id}` not found")));
    };
    if let Some(lid) = args["libraryId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let entry = crate::audio::library::find_library_track(lid)
            .ok_or_else(|| ToolError::not_found(format!("Unknown library audio `{lid}`")))?;
        if entry.kind != clip.kind {
            return Err(ToolError::invalid(format!(
                "Cannot swap {:?} clip `{id}` to {:?} library asset `{lid}`.",
                clip.kind, entry.kind
            )));
        }
        let cache = ctx
            .cache_root
            .map(std::path::Path::to_path_buf)
            .or_else(super::default_cache_root)
            .unwrap_or_else(std::env::temp_dir);
        if lid.starts_with("proc.")
            && args.get("proceduralRecipe").is_none()
            && let Some(recipe) = crate::audio::proc_sfx::build_procedural_preset(lid, None, None)
        {
            let ffmpeg_opt = super::delivery::locate_bundled_ffmpeg(ctx)
                .ok()
                .or_else(|| super::delivery::find_helper_binary(ctx, "ffmpeg"));
            let cached = crate::audio::proc_sfx::ensure_cached_procedural_sfx(
                &recipe,
                &cache,
                ffmpeg_opt.as_deref(),
            )
            .map_err(ToolError::invalid)?;
            clip.asset_path = cached.asset_path.to_string_lossy().into_owned();
            clip.procedural_recipe = Some(recipe);
            if clip.kind == crate::audio::library::AudioClipKind::Sfx {
                if args.get("endMs").is_none() {
                    clip.end_flicks =
                        clip.start_flicks + ms_to_flicks(i64::from(cached.duration_ms));
                }
                if args.get("syncPointMs").is_none() {
                    clip.sync_point_flicks = ((cached.sync_at_ms.max(0.0)
                        * (FLICKS_PER_SECOND as f64))
                        / 1000.0)
                        .round() as i64;
                }
                if args.get("underVoiceoverDb").is_none() {
                    clip.under_voiceover_db =
                        Some(crate::audio::proc_sfx::DEFAULT_PROC_SFX_UNDER_VO_DB);
                }
            }
        } else {
            let resolved_path = crate::audio::library::resolve_library_audio_path(lid, &cache)
                .map_err(ToolError::internal)?;
            clip.asset_path = resolved_path.to_string_lossy().into_owned();
            if args.get("proceduralRecipe").is_none() {
                clip.procedural_recipe = None;
            }
            if clip.kind == crate::audio::library::AudioClipKind::Music {
                let dur_ms = ((clip.end_flicks - clip.start_flicks) * 1000 / FLICKS_PER_SECOND)
                    .clamp(1000, 300_000) as u32;
                if clip.end_mode == crate::model::audio_mix::AudioEndMode::MusicalSting
                    && crate::audio::library::find_bundled_music(lid).is_none()
                    && let Ok(sting_path) =
                        crate::audio::library::ensure_library_wav_with_sting(lid, &cache, dur_ms)
                {
                    clip.asset_path = sting_path.to_string_lossy().into_owned();
                    clip.loop_to_fit = false;
                } else if args.get("loopToFit").is_none() {
                    clip.loop_to_fit = true;
                }
            } else if clip.kind == crate::audio::library::AudioClipKind::Sfx {
                if args.get("endMs").is_none() {
                    clip.end_flicks =
                        clip.start_flicks + ms_to_flicks(i64::from(entry.duration_ms));
                }
                let sfx_meta = crate::audio::library::find_bundled_sfx(lid);
                if args.get("syncPointMs").is_none() {
                    clip.sync_point_flicks = sfx_meta
                        .map(|m| {
                            ((m.sync_at_ms.max(0.0) * (FLICKS_PER_SECOND as f64)) / 1000.0).round()
                                as i64
                        })
                        .unwrap_or(0);
                }
                if args.get("underVoiceoverDb").is_none() {
                    clip.under_voiceover_db = sfx_meta.map(|m| m.under_voiceover_db);
                }
            }
        }
        clip.library_id = Some(lid.to_string());
        if args.get("title").and_then(Value::as_str).is_none() {
            clip.title = entry.title;
        }
    } else if let Some(path) = args["assetPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let candidate = std::path::Path::new(path);
        let is_bundled = crate::audio::library::bundled_sfx_entries()
            .iter()
            .any(|s| s.file_path == candidate)
            || crate::audio::library::bundled_music_entries()
                .iter()
                .any(|m| m.file_path == candidate);
        if !is_bundled {
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_asset_reference_path(path)
                .map_err(ToolError::from)?;
            if candidate.is_file() {
                crate::catalog::validators::validate_audio_import_file(candidate, None)
                    .map_err(ToolError::from)?;
            }
        }
        clip.asset_path = path.to_string();
        clip.library_id = None;
        if clip.kind == crate::audio::library::AudioClipKind::Music
            && args.get("loopToFit").is_none()
        {
            clip.loop_to_fit = true;
        }
        if args.get("proceduralRecipe").is_none() {
            clip.procedural_recipe = None;
        }
        if args.get("title").and_then(Value::as_str).is_none()
            && let Some(stem) = candidate.file_stem().and_then(|s| s.to_str())
            && !stem.trim().is_empty()
        {
            clip.title = stem.trim().to_string();
        }
    }
    if let Some(t) = args["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clip.title = t.to_string();
    }
    if let Some(rec_val) = args.get("proceduralRecipe") {
        if rec_val.is_null() {
            clip.procedural_recipe = None;
        } else {
            let parsed: crate::audio::proc_sfx::ProceduralSfxRecipe =
                serde_json::from_value(rec_val.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid `proceduralRecipe`: {e}")))?;
            parsed
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            let cache = ctx
                .cache_root
                .map(std::path::Path::to_path_buf)
                .or_else(super::default_cache_root)
                .unwrap_or_else(std::env::temp_dir);
            let ffmpeg_opt = super::delivery::locate_bundled_ffmpeg(ctx)
                .ok()
                .or_else(|| super::delivery::find_helper_binary(ctx, "ffmpeg"));
            let cached = crate::audio::proc_sfx::ensure_cached_procedural_sfx(
                &parsed,
                &cache,
                ffmpeg_opt.as_deref(),
            )
            .map_err(ToolError::invalid)?;
            clip.asset_path = cached.asset_path.to_string_lossy().into_owned();
            if args.get("endMs").is_none() {
                clip.end_flicks = clip.start_flicks + ms_to_flicks(i64::from(cached.duration_ms));
            }
            if args.get("syncPointMs").is_none() {
                clip.sync_point_flicks = ((cached.sync_at_ms.max(0.0) * (FLICKS_PER_SECOND as f64))
                    / 1000.0)
                    .round() as i64;
            }
            if clip.kind == crate::audio::library::AudioClipKind::Sfx
                && args.get("underVoiceoverDb").is_none()
            {
                clip.under_voiceover_db =
                    Some(crate::audio::proc_sfx::DEFAULT_PROC_SFX_UNDER_VO_DB);
            }
            clip.procedural_recipe = Some(parsed);
        }
    }
    if let Some(v) = args["startMs"].as_i64() {
        clip.start_flicks = ms_to_flicks(v);
    }
    if let Some(v) = args["endMs"].as_i64() {
        clip.end_flicks = ms_to_flicks(v);
    }
    if let Some(v) = args["sourceOffsetMs"].as_i64() {
        clip.source_offset_flicks = ms_to_flicks(v);
    }
    if let Some(v) = args["gainDb"].as_f64() {
        clip.gain_db = v;
    }
    if let Some(v) = args["duckingDb"].as_f64() {
        clip.ducking_db = v;
    }
    if let Some(v) = args["fadeInMs"].as_u64() {
        clip.fade_in_ms = v as u32;
    }
    if let Some(v) = args["fadeOutMs"].as_u64() {
        clip.fade_out_ms = v as u32;
    }
    if let Some(v) = args["loopToFit"].as_bool() {
        clip.loop_to_fit = v;
    }
    if let Some(v) = args["muted"].as_bool() {
        clip.muted = v;
    }
    if let Some(v) = args.get("syncPointMs").and_then(Value::as_f64) {
        clip.sync_point_flicks = ((v * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64;
    }
    if let Some(v) = args.get("userNudgeMs").and_then(Value::as_f64) {
        clip.user_nudge_flicks = ((v * (FLICKS_PER_SECOND as f64)) / 1000.0).round() as i64;
    }
    if let Some(v) = args.get("rate").and_then(Value::as_f64) {
        clip.rate = v;
    }
    if let Some(vo_val) = args.get("underVoiceoverDb") {
        if vo_val.is_null() {
            clip.under_voiceover_db = None;
        } else if let Some(v) = vo_val.as_f64() {
            clip.under_voiceover_db = Some(v);
        }
    }
    if let Some(v) = args.get("crossfadePrevMs").and_then(Value::as_u64) {
        clip.crossfade_prev_ms = v as u32;
    }
    if let Some(fx_val) = args.get("effectPreset").filter(|v| !v.is_null()) {
        clip.effect_preset = serde_json::from_value(fx_val.clone())
            .map_err(|_| ToolError::invalid("Invalid `effectPreset`."))?;
    }
    if let Some(op_val) = args.get("orphanPolicy").filter(|v| !v.is_null()) {
        clip.orphan_policy = serde_json::from_value(op_val.clone())
            .map_err(|_| ToolError::invalid("Invalid `orphanPolicy`."))?;
    }
    if let Some(v) = args["label"].as_str() {
        let trimmed = v.trim();
        clip.label = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(em) = args.get("endMode").filter(|v| !v.is_null()) {
        clip.end_mode = serde_json::from_value(em.clone())
            .map_err(|_| ToolError::invalid("Invalid `endMode` (`fade` or `musical_sting`)."))?;
        if clip.kind == crate::audio::library::AudioClipKind::Music
            && clip.end_mode == crate::model::audio_mix::AudioEndMode::MusicalSting
            && let Some(ref lid) = clip.library_id
        {
            let dur_ms = ((clip.end_flicks - clip.start_flicks) * 1000 / FLICKS_PER_SECOND)
                .clamp(1000, 300_000) as u32;
            let cache = super::default_cache_root().unwrap_or_else(std::env::temp_dir);
            if let Ok(sting_path) =
                crate::audio::library::ensure_library_wav_with_sting(lid, &cache, dur_ms)
            {
                clip.asset_path = sting_path.to_string_lossy().into_owned();
                clip.loop_to_fit = false;
                clip.fade_out_ms = 0;
            }
        }
    }
    if let Some(anchor_val) = args.get("anchor") {
        if anchor_val.is_null() {
            let cur_id = clip.id.clone();
            let has_explicit_bounds = args.get("startMs").is_some() || args.get("endMs").is_some();
            // If detaching without explicit startMs/endMs, freeze current resolved start/end flicks onto the clip before clearing `anchor`!
            let resolved_now = (!has_explicit_bounds)
                .then(|| {
                    crate::model::audio_mix::resolve_audio_clips_with_words(
                        &working.project,
                        &working.cuts,
                        &working.words,
                    )
                    .into_iter()
                    .find(|r| r.clip.id == cur_id)
                })
                .flatten();
            if let Some(slot) = working
                .project
                .audio_clips
                .iter_mut()
                .find(|c| c.id == cur_id)
            {
                if let Some(res) = resolved_now
                    && res.anchor_resolved
                {
                    let base_dur = (slot.end_flicks - slot.start_flicks).max(1);
                    slot.start_flicks = res.resolved_start_flicks;
                    slot.end_flicks = res.resolved_start_flicks + base_dur;
                    slot.source_offset_flicks = res.effective_source_offset_flicks;
                }
                slot.anchor = None;
            }
        } else {
            let mut parsed: crate::model::audio_mix::AudioClipAnchor =
                serde_json::from_value(anchor_val.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid audio clip `anchor`: {e}")))?;
            normalize_and_validate_audio_anchor(&working.project, &working.words, &mut parsed)?;
            if let Some(slot) = working.project.audio_clips.iter_mut().find(|c| c.id == id) {
                slot.anchor = Some(parsed);
            }
        }
    }
    let updated_slot = working
        .project
        .audio_clips
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| ToolError::not_found(format!("Audio clip `{id}` not found")))?;
    let updated_id = updated_slot.id.clone();
    let updated_title = updated_slot.title.clone();
    working.project.audio_clips.sort_by_key(|c| c.start_flicks);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    let resolved_clip = crate::model::audio_mix::resolve_audio_clips_with_words(
        &working.project,
        &working.cuts,
        &working.words,
    )
    .into_iter()
    .find(|r| r.clip.id == updated_id)
    .map(|r| serialize_resolved_audio_clip(&r))
    .unwrap_or_else(|| json!({}));
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "audioClip": resolved_clip
        }),
        mutated: true,
        undo_label: format!("Update audio: {updated_title}"),
    })
}

fn delete_audio_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing audio clip `id`"))?;
    let mut working = doc.clone();
    let before = working.project.audio_clips.len();
    working.project.audio_clips.retain(|c| c.id != id);
    if working.project.audio_clips.len() == before {
        return Err(ToolError::not_found(format!("Audio clip `{id}` not found")));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id
        }),
        mutated: true,
        undo_label: "Remove audio clip".into(),
    })
}

fn set_clip_filters(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::color::{ColorGrade, ColorGradeScope};

    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let scope = match args["scope"].as_str().unwrap_or("camera_only") {
        "camera_only" => ColorGradeScope::CameraOnly,
        "all_tracks" => ColorGradeScope::AllTracks,
        other => return Err(ToolError::invalid(format!("Invalid color scope `{other}`"))),
    };

    let mut working = doc.clone();
    let existing = working
        .project
        .color_grades
        .iter()
        .find(|g| g.source_id == source_id)
        .cloned();
    let mut grade = existing.unwrap_or(ColorGrade {
        source_id: source_id.clone(),
        scope,
        exposure: 0.0,
        contrast: 1.0,
        saturation: 1.0,
        temperature_k: 6500.0,
        tint: 0.0,
        lut_path: None,
        lut_intensity: 1.0,
        preset_id: None,
        intensity: 1.0,
        portrait_background_blur: 0.0,
        dim_behind_overlay: 0.0,
    });
    if args.get("scope").is_some() {
        grade.scope = scope;
    }
    if let Some(v) = args["portraitBackgroundBlur"].as_f64() {
        grade.portrait_background_blur = v;
    }
    if let Some(v) = args["dimBehindOverlay"].as_f64() {
        grade.dim_behind_overlay = v;
    }
    if let Some(v) = args["exposure"].as_f64() {
        grade.exposure = v;
    }
    if let Some(v) = args["contrast"].as_f64() {
        grade.contrast = v;
    }
    if let Some(v) = args["saturation"].as_f64() {
        grade.saturation = v;
    }
    if let Some(v) = args["temperatureK"].as_f64() {
        grade.temperature_k = v;
    }
    if let Some(v) = args["tint"].as_f64() {
        grade.tint = v;
    }
    if let Some(v) = args["lutPath"].as_str() {
        let trimmed = v.trim();
        grade.lut_path = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(v) = args["lutIntensity"].as_f64() {
        grade.lut_intensity = v;
    }

    working
        .project
        .color_grades
        .retain(|g| g.source_id != source_id);
    working.project.color_grades.push(grade.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "colorGrade": grade
        }),
        mutated: true,
        undo_label: "Adjust camera color & look".into(),
    })
}

fn list_filter_presets(current_revision: u64) -> ToolResult<ToolOutcome> {
    let presets = crate::model::color::builtin_filter_presets();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": presets.len(),
            "presets": presets
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn apply_filter_preset(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let (dna_preset, dna_intensity) = crate::memory::resolved_filter_defaults(&effective);
    let explicit_preset = args["presetId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string);
    let preset_id = explicit_preset
        .or(dna_preset)
        .ok_or_else(|| ToolError::invalid("Missing required `presetId`."))?;
    let scope_all = match args["scope"].as_str().unwrap_or("single") {
        "all" => true,
        "single" => false,
        other => {
            return Err(ToolError::invalid(format!(
                "Invalid filter scope `{other}`"
            )));
        }
    };

    if preset_id.eq_ignore_ascii_case("none") {
        return clear_clip_filter(
            doc,
            current_revision,
            &json!({
                "sourceId": args["sourceId"],
                "all": scope_all
            }),
        );
    }

    let preset = crate::model::color::find_filter_preset(&preset_id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown filter preset `{preset_id}`")))?;
    let intensity = args["intensity"].as_f64().unwrap_or(dna_intensity);
    if !intensity.is_finite() || !(0.0..=1.0).contains(&intensity) {
        return Err(ToolError::invalid(
            "Filter intensity must be in [0.0, 1.0].",
        ));
    }

    let targets: Vec<String> = if scope_all {
        doc.project
            .sources()
            .iter()
            .map(|s| s.id.as_uuid().to_string())
            .collect()
    } else {
        vec![resolve_source_id(doc, args["sourceId"].as_str())?]
    };
    if targets.is_empty() {
        return Err(ToolError::not_found("Project has no clips to filter."));
    }

    let mut working = doc.clone();
    let mut applied = Vec::with_capacity(targets.len());
    for sid in &targets {
        let grade = preset.to_color_grade(sid.clone(), intensity);
        working.project.color_grades.retain(|g| g.source_id != *sid);
        working.project.color_grades.push(grade.clone());
        applied.push(grade);
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "presetId": preset.id,
            "scope": if scope_all { "all" } else { "single" },
            "appliedCount": applied.len(),
            "colorGrades": applied
        }),
        mutated: true,
        undo_label: if scope_all {
            format!("Apply {} filter to all clips", preset.name)
        } else {
            format!("Apply {} filter", preset.name)
        },
    })
}

fn clear_clip_filter(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let all = args["all"].as_bool().unwrap_or(false);
    let mut working = doc.clone();
    let before = working.project.color_grades.len();
    if all {
        working.project.color_grades.clear();
    } else {
        let sid = resolve_source_id(doc, args["sourceId"].as_str())?;
        working.project.color_grades.retain(|g| g.source_id != sid);
    }
    let mutated = working.project.color_grades.len() != before;
    if mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        *doc = working;
    }
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "cleared": mutated
        }),
        mutated,
        undo_label: if all {
            "Reset filters on all clips".into()
        } else {
            "Reset clip filter".into()
        },
    })
}

fn playable_durations_ms(doc: &Document) -> Vec<i64> {
    crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map(|c| {
            c.segments
                .into_iter()
                .map(|s| (s.raw_end_ms - s.raw_start_ms).round() as i64)
                .collect()
        })
        .unwrap_or_default()
}

fn list_transition_presets(current_revision: u64) -> ToolResult<ToolOutcome> {
    let presets = crate::model::transition::builtin_all_transition_presets();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": presets.len(),
            "presets": presets
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn list_transitions(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    let clock = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute playable seams: {e}")))?;
    let durs = playable_durations_ms(doc);
    let resolved =
        crate::model::transition::resolve_effective_transitions(&durs, &doc.project.transitions);
    let resolved_enriched: Vec<Value> = resolved
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
            if let Some(seam) = clock.seams.get(r.seam_index as usize)
                && let Some(obj) = v.as_object_mut()
            {
                obj.insert("seamKind".into(), json!(seam.seam_kind));
                obj.insert("leftSourceEndMs".into(), json!(seam.left_source_end_ms));
                obj.insert(
                    "rightSourceStartMs".into(),
                    json!(seam.right_source_start_ms),
                );
            }
            v
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "seamCount": clock.seams.len(),
            "editedDurationMs": (clock.edited_duration_ms * 100.0).round() / 100.0,
            "renderedDurationMs": (clock.rendered_duration_ms * 100.0).round() / 100.0,
            "seams": clock.seams,
            "transitions": doc.project.transitions,
            "resolved": resolved_enriched
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn set_transition(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use crate::model::transition::{ClipTransition, MAX_TRANSITIONS, TransitionKind};

    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let (dna_kind, dna_dur_ms, dna_j_cut_ms) =
        crate::memory::resolved_transition_defaults(&effective);

    let seam_index = args["seamIndex"]
        .as_u64()
        .ok_or_else(|| ToolError::invalid("Missing required `seamIndex`."))?
        as u32;
    let raw_kind_opt = args["kind"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
    let kind = match raw_kind_opt {
        Some(raw) if raw.eq_ignore_ascii_case("none") => {
            return delete_transition(doc, current_revision, &json!({ "seamIndex": seam_index }));
        }
        Some(raw) => TransitionKind::parse(raw)
            .ok_or_else(|| ToolError::invalid(format!("Unknown transition kind `{raw}`.")))?,
        None => dna_kind.ok_or_else(|| ToolError::invalid("Missing required `kind`."))?,
    };
    let duration_ms = args["durationMs"]
        .as_u64()
        .map(|v| v as u32)
        .unwrap_or(dna_dur_ms);

    let clock = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute playable seams: {e}")))?;
    let seam_count = clock.seams.len();
    if seam_count == 0 {
        return Err(ToolError::conflict(
            "Need at least two clips on the timeline to add a transition.",
        ));
    }
    if (seam_index as usize) >= seam_count {
        return Err(ToolError::not_found(format!(
            "Seam index {seam_index} out of range (only {seam_count} clip seams)."
        )));
    }

    let mut working = doc.clone();
    let existing_id = working
        .project
        .transitions
        .iter()
        .find(|t| t.seam_index == seam_index)
        .map(|t| t.id.clone());
    let left_inst = clock.segments[seam_index as usize].instance_id.clone();
    let right_inst = clock.segments[seam_index as usize + 1].instance_id.clone();
    let (left_instance_id, right_instance_id) = match (left_inst, right_inst) {
        (Some(l), Some(r)) if l != r => (Some(l), Some(r)),
        _ => (None, None),
    };
    let stinger_overlay_path = if let Some(raw_stinger) = args["stingerOverlayPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = ctx;
        let validated = super::security::SandboxPolicy::from_env_or_os(false)
            .validate_asset_reference_path(raw_stinger)
            .map_err(ToolError::from)?;
        Some(validated.to_string_lossy().into_owned())
    } else {
        None
    };
    let paired_sfx_id = args["pairedSfxId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref sfx_id) = paired_sfx_id
        && crate::audio::library::find_library_track(sfx_id).is_none()
    {
        return Err(ToolError::invalid(format!(
            "Unknown pairedSfxId `{sfx_id}` in built-in CC0 SFX catalog."
        )));
    }

    let transition = ClipTransition {
        id: existing_id.unwrap_or_else(|| format!("trn-{}", Uuid::now_v7())),
        seam_index,
        kind,
        duration_ms,
        left_instance_id,
        right_instance_id,
        label: args["label"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        audio_lead_in_ms: args["audioLeadInMs"]
            .as_u64()
            .map(|v| v as u32)
            .unwrap_or(dna_j_cut_ms),
        audio_trail_ms: args["audioTrailMs"].as_u64().unwrap_or(0) as u32,
        stinger_overlay_path,
        paired_sfx_id: paired_sfx_id.clone(),
    };
    working
        .project
        .transitions
        .retain(|t| t.seam_index != seam_index);
    if working.project.transitions.len() >= MAX_TRANSITIONS {
        return Err(ToolError::conflict("Maximum transitions reached"));
    }
    working.project.transitions.push(transition.clone());
    working.project.transitions.sort_by_key(|t| t.seam_index);

    // Always clear any prior paired transition SFX clip on this seam (`GFX-09`), then add new one if `pairedSfxId` is set.
    let seam_tag = format!("paired-seam-{seam_index}");
    working
        .project
        .audio_clips
        .retain(|c| c.label.as_deref() != Some(seam_tag.as_str()));
    if let Some(ref sfx_id) = paired_sfx_id {
        let _ = add_audio_clip(
            &mut working,
            current_revision,
            &json!({
                "kind": "sfx",
                "libraryId": sfx_id,
                "label": seam_tag,
                "anchor": {
                    "kind": "seam",
                    "seamIndex": seam_index
                }
            }),
            ctx,
        )?;
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "transition": transition
        }),
        mutated: true,
        undo_label: format!("Add {} transition", kind.display_name()),
    })
}

fn delete_transition(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let seam_opt = args["seamIndex"].as_u64().map(|v| v as u32);
    let id_opt = args["id"].as_str().map(str::trim).filter(|s| !s.is_empty());
    if seam_opt.is_none() && id_opt.is_none() {
        return Err(ToolError::invalid("Provide `seamIndex` or `id`."));
    }
    let mut working = doc.clone();
    let before_trn = working.project.transitions.len();
    let before_clips = working.project.audio_clips.len();
    let mut removed_seams: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    if let Some(seam) = seam_opt {
        removed_seams.insert(seam);
    }
    working.project.transitions.retain(|t| {
        if let Some(seam) = seam_opt
            && t.seam_index == seam
        {
            removed_seams.insert(t.seam_index);
            return false;
        }
        if let Some(id) = id_opt
            && t.id == id
        {
            removed_seams.insert(t.seam_index);
            return false;
        }
        true
    });
    if !removed_seams.is_empty() {
        working.project.audio_clips.retain(|c| {
            let Some(lbl) = c.label.as_deref() else {
                return true;
            };
            !removed_seams
                .iter()
                .any(|s| lbl == format!("paired-seam-{s}"))
        });
    }
    let mutated = working.project.transitions.len() != before_trn
        || working.project.audio_clips.len() != before_clips;
    if mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        *doc = working;
    }
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "deleted": mutated
        }),
        mutated,
        undo_label: "Remove transition".into(),
    })
}

fn apply_transition_to_all(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::transition::{
        ClipTransition, DEFAULT_TRANSITION_MS, MAX_TRANSITIONS, TransitionKind,
    };

    let raw_kind = args["kind"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing required `kind`."))?;
    let mut working = doc.clone();
    if raw_kind.trim().eq_ignore_ascii_case("none") {
        let before_clips = working.project.audio_clips.len();
        working.project.audio_clips.retain(|c| {
            !c.label
                .as_deref()
                .is_some_and(|l| l.starts_with("paired-seam-"))
        });
        let mutated = !working.project.transitions.is_empty()
            || working.project.audio_clips.len() != before_clips;
        working.project.transitions.clear();
        if mutated {
            working
                .validate()
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            *doc = working;
        }
        return Ok(ToolOutcome {
            payload: json!({
                "revision": if mutated { current_revision + 1 } else { current_revision },
                "cleared": mutated
            }),
            mutated,
            undo_label: "Clear all transitions".into(),
        });
    }

    let kind = TransitionKind::parse(raw_kind)
        .ok_or_else(|| ToolError::invalid(format!("Unknown transition kind `{raw_kind}`.")))?;
    let duration_ms = args["durationMs"]
        .as_u64()
        .map(|v| v as u32)
        .unwrap_or(DEFAULT_TRANSITION_MS);
    let clock = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not compute playable seams: {e}")))?;
    let seam_count = clock.seams.len().min(MAX_TRANSITIONS);
    if seam_count == 0 {
        return Err(ToolError::conflict(
            "Need at least two clips on the timeline to apply transitions.",
        ));
    }

    working.project.audio_clips.retain(|c| {
        !c.label
            .as_deref()
            .is_some_and(|l| l.starts_with("paired-seam-"))
    });
    working.project.transitions.clear();
    for seam in 0..seam_count {
        let left_inst = clock.segments[seam].instance_id.clone();
        let right_inst = clock.segments[seam + 1].instance_id.clone();
        let (left_instance_id, right_instance_id) = match (left_inst, right_inst) {
            (Some(l), Some(r)) if l != r => (Some(l), Some(r)),
            _ => (None, None),
        };
        working.project.transitions.push(ClipTransition {
            id: format!("trn-{}", Uuid::now_v7()),
            seam_index: seam as u32,
            kind,
            duration_ms,
            left_instance_id,
            right_instance_id,
            label: None,
            audio_lead_in_ms: 0,
            audio_trail_ms: 0,
            stinger_overlay_path: None,
            paired_sfx_id: None,
        });
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "appliedCount": seam_count,
            "kind": kind,
            "durationMs": duration_ms
        }),
        mutated: true,
        undo_label: format!("Apply {} to all clips", kind.display_name()),
    })
}

fn list_export_presets(doc: &Document, current_revision: u64) -> ToolResult<ToolOutcome> {
    use crate::export::presets::{ExportPresetSpec, recommend_preset_for_project};
    let recommended = recommend_preset_for_project(doc);
    let presets: Vec<Value> = ExportPresetSpec::builtin_presets()
        .into_iter()
        .map(|p| {
            let args = p.ffmpeg_encode_args();
            json!({
                "preset": p,
                "ffmpegArgs": args
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "recommendedPresetId": recommended,
            "presets": presets
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn list_animation_templates(current_revision: u64) -> ToolResult<ToolOutcome> {
    use crate::model::animation::AnimationTemplateId;
    let items: Vec<Value> = AnimationTemplateId::ALL
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "name": id.display_name(),
                "description": id.description()
            })
        })
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "templates": items
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn apply_animation_template_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "template": {
                "type": "string",
                "enum": [
                    "lower_third",
                    "step_badge",
                    "chapter_card",
                    "hook_title_card",
                    "big_stat_counter",
                    "vs_comparison_card",
                    "prompt_command_bar",
                    "social_cta_endcard"
                ]
            },
            "sourceId": { "type": "string" },
            "startMs": { "type": "integer" },
            "endMs": { "type": "integer" },
            "title": { "type": "string" },
            "subtitle": { "type": "string" },
            "accentColor": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
            "placement": { "type": "string", "enum": ["auto", "top", "center", "bottom"], "description": "Optional vertical placement override (default `auto`: respects get_subject_framing freeZones and avoids bottom captions)." },
            "label": { "type": "string", "maxLength": 120 },
            "behindSubject": { "type": "boolean", "description": "Composite graphic cleanly behind the segmented foreground speaker." },
            "eyebrow": { "type": "string", "description": "Optional eyebrow pill text for `hook_title_card`." },
            "from": { "type": "number", "description": "Starting counter number for `big_stat_counter`." },
            "to": { "type": "number", "description": "Target counter number for `big_stat_counter`." },
            "suffix": { "type": "string", "description": "Counter suffix (e.g. '× FASTER') for `big_stat_counter`." },
            "caption": { "type": "string", "description": "Caption subline for `big_stat_counter`." },
            "leftLabel": { "type": "string", "description": "Left/Before header for `vs_comparison_card`." },
            "leftText": { "type": "string", "description": "Left/Before body for `vs_comparison_card`." },
            "rightLabel": { "type": "string", "description": "Right/After header for `vs_comparison_card`." },
            "rightText": { "type": "string", "description": "Right/After body for `vs_comparison_card`." },
            "handle": { "type": "string", "description": "Handle or URL subline for `social_cta_endcard`." },
            "eventsMs": {
                "type": "object",
                "additionalProperties": { "type": "integer", "minimum": 0, "maximum": 300000 },
                "description": "Optional map of named internal graphic event timestamps in animation-local ms (e.g. `{\"bar_land\": 2000}`) for SFX `VisualElement` sync."
            }
        },
        "required": ["template", "startMs", "endMs"],
        "additionalProperties": false
    })
}

fn add_broll_cutaway_schema() -> Value {
    json!({
        "type": "object",
        "required": ["startMs", "endMs", "mode"],
        "properties": {
            "assetPath": { "type": "string", "description": "Absolute local file path of a video or image B-roll asset (provide assetPath or mediaId)." },
            "mediaId": { "type": "string", "description": "Previously imported mediaId from `import_media`." },
            "sourceId": { "type": "string" },
            "startMs": { "type": "integer", "minimum": 0 },
            "endMs": { "type": "integer", "minimum": 1 },
            "sourceOffsetMs": { "type": "integer", "minimum": 0 },
            "mode": { "type": "string", "enum": ["fullscreen", "floating_card", "split_top_bottom"] },
            "frameStyle": { "type": "string", "enum": ["none", "rounded_shadow", "macos_window", "phone_mockup"] },
            "kenBurns": {
                "type": "object",
                "properties": {
                    "startScale": { "type": "number", "minimum": 0.8, "maximum": 2.5 },
                    "endScale": { "type": "number", "minimum": 0.8, "maximum": 2.5 },
                    "panX": { "type": "number", "minimum": -0.5, "maximum": 0.5 },
                    "panY": { "type": "number", "minimum": -0.5, "maximum": 0.5 }
                }
            },
            "audioBehavior": { "type": "string", "enum": ["mute_broll", "mix"], "description": "Default `mute_broll` keeps primary speaker voiceover continuous underneath." },
            "track": { "type": "string", "enum": ["V2", "V3"] },
            "fadeMs": { "type": "integer", "minimum": 0, "maximum": 2000 }
        },
        "additionalProperties": false
    })
}

fn apply_animation_template(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    use crate::model::animation::{
        AnimationLayoutContext, AnimationPlacement, AnimationTemplateId, AnimationTemplateParams,
        ClipAnimation, ClipScope, build_animation_template_with_params,
    };
    let template: AnimationTemplateId =
        serde_json::from_value(args["template"].clone()).map_err(|_| {
            ToolError::invalid("Invalid `template` (lower_third, step_badge, chapter_card, hook_title_card, big_stat_counter, vs_comparison_card, prompt_command_bar, social_cta_endcard)")
        })?;
    let effective = crate::memory::resolve_document_effective_style(doc, None);
    let brand_defaults = crate::memory::resolved_brand_animation_fields(template, &effective);

    let placement: AnimationPlacement = match args.get("placement") {
        Some(val) if !val.is_null() => serde_json::from_value(val.clone())
            .map_err(|_| ToolError::invalid("Invalid `placement` (auto, top, center, bottom)"))?,
        _ => crate::memory::resolved_animation_placement(&effective),
    };
    let source_id_str = resolve_source_id(doc, args["sourceId"].as_str())?;
    let source = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == source_id_str)
        .ok_or_else(|| ToolError::not_found("Source not found"))?;
    let start_ms = args["startMs"].as_i64().unwrap_or(0);
    let end_ms = args["endMs"].as_i64().unwrap_or(0);
    if end_ms <= start_ms {
        return Err(ToolError::invalid("`endMs` must be greater than `startMs`"));
    }
    let explicit_title = args["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string);
    let resolved_title = explicit_title
        .or(brand_defaults.title.clone())
        .ok_or_else(|| ToolError::invalid("`title` must be non-empty"))?;
    let title = resolved_title.as_str();
    let resolved_subtitle = args["subtitle"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .or(brand_defaults.subtitle.as_deref());
    let resolved_handle = args["handle"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .or(brand_defaults.handle.as_deref());
    let resolved_accent = args["accentColor"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(Some(brand_defaults.accent_hex.as_str()));
    let dur_sec = (end_ms - start_ms) as f64 / 1000.0;
    let captions_at_bottom = doc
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
            .is_some_and(|a| a.position.y >= 0.62);
    let layout_ctx = AnimationLayoutContext {
        is_vertical_9x16: doc.project.is_portrait_9x16(),
        captions_enabled: doc.captions.enabled,
        captions_at_bottom,
        placement,
    };
    let preferred_free_y = if placement == AnimationPlacement::Auto {
        super::perception::cached_subject_framing(doc, &source_id_str, ctx).and_then(|framing| {
            framing
                .free_zones
                .iter()
                .find(|z| z.region == "top")
                .or_else(|| framing.free_zones.first())
                .map(|z| (z.y_min + z.y_max) * 0.5)
        })
    } else {
        None
    };
    let scene = build_animation_template_with_params(
        template,
        title,
        dur_sec,
        layout_ctx,
        AnimationTemplateParams {
            subtitle: resolved_subtitle,
            accent_hex: resolved_accent,
            eyebrow: args["eyebrow"].as_str(),
            stat_from: args["from"].as_f64(),
            stat_to: args["to"].as_f64(),
            stat_suffix: args["suffix"].as_str(),
            caption: args["caption"].as_str(),
            left_label: args["leftLabel"].as_str(),
            left_text: args["leftText"].as_str(),
            right_label: args["rightLabel"].as_str(),
            right_text: args["rightText"].as_str(),
            handle: resolved_handle,
            preferred_free_y,
        },
    );
    let anim_id = format!("anim-{}", Uuid::now_v7());
    let anim_label = args["label"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| scene.title.clone());
    let behind_subject = args["behindSubject"]
        .as_bool()
        .or(brand_defaults.behind_subject)
        .unwrap_or(false);
    let mut events_ms: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let anim_dur_ms = (end_ms - start_ms).max(100) as u32;
    events_ms.insert("enter_peak".into(), (anim_dur_ms / 5).clamp(80, 450));
    if matches!(
        template,
        crate::model::animation::AnimationTemplateId::BigStatCounter
    ) {
        let land = ((f64::from(anim_dur_ms) * 0.62).round() as u32).clamp(150, anim_dur_ms);
        events_ms.insert("counter_land".into(), land);
        events_ms.insert("bar_land".into(), land);
    }
    if let Some(ev_obj) = args.get("eventsMs").and_then(Value::as_object) {
        for (k, v) in ev_obj {
            let ms = v.as_u64().ok_or_else(|| {
                ToolError::invalid("`eventsMs` values must be non-negative integers.")
            })?;
            if ms > 300_000 {
                return Err(ToolError::invalid("`eventsMs` timestamp exceeds 300000ms."));
            }
            events_ms.insert(k.clone(), ms as u32);
        }
    }
    let anim = ClipAnimation {
        id: Some(anim_id.clone()),
        label: Some(anim_label.clone()),
        scope: ClipScope {
            source: source.id,
            start: ms_to_flicks(start_ms),
            end: ms_to_flicks(end_ms),
        },
        scene,
        reference: None,
        image: None,
        behind_subject,
        events_ms,
    };
    let mut working = doc.clone();
    working.project.animations.retain(|a| a.scope != anim.scope);
    working.project.animations.push(anim.clone());
    working.project.animations.sort_by_key(|a| a.scope);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "id": anim_id,
            "label": anim_label,
            "behindSubject": behind_subject,
            "template": template,
            "title": anim.scene.title,
            "layerCount": anim.scene.layers.len()
        }),
        mutated: true,
        undo_label: format!("Add {}", template.display_name()),
    })
}

fn resolve_media_tools_for_import(
    ctx: &super::ToolContext<'_>,
) -> Option<crate::media::locate::MediaTools> {
    let ffmpeg = super::delivery::locate_bundled_ffmpeg(ctx)
        .ok()
        .or_else(|| super::delivery::find_helper_binary(ctx, "ffmpeg"))?;
    let ffprobe = super::delivery::find_helper_binary(ctx, "ffprobe").or_else(|| {
        let cand = ffmpeg.with_file_name(crate::media::locate::platform_exe_name("ffprobe"));
        cand.is_file().then_some(cand)
    })?;
    Some(crate::media::locate::MediaTools { ffmpeg, ffprobe })
}

fn sanitize_untrusted_media_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "Imported Media".into();
    }
    trimmed.chars().take(120).collect()
}

fn import_media(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let raw_path = args["path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("Missing non-empty `path`."))?;
    let sandbox = super::security::SandboxPolicy::from_env_or_os(false);
    let _validated = sandbox.validate_read_path(raw_path).map_err(|e| match e {
        super::security::SecurityError::Io(_) => ToolError::not_found(format!(
            "Media file does not exist or is not accessible: `{raw_path}`."
        )),
        other => ToolError::from(other),
    })?;
    let path = std::path::Path::new(raw_path);
    if !path.is_file() {
        return Err(ToolError::not_found(format!(
            "Media file does not exist or is not a regular file: `{raw_path}`."
        )));
    }
    let role = args["role"].as_str().unwrap_or("broll");
    if !crate::media::probe::is_supported_extension_for_role(path, role) {
        return Err(ToolError::invalid(format!(
            "Unsupported file extension for role `{role}`: `{raw_path}`."
        )));
    }
    let raw_label = args["label"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Imported Media".into());
    let label = sanitize_untrusted_media_label(&raw_label);

    let mut working = doc.clone();
    if role == "primary" {
        let tools = resolve_media_tools_for_import(ctx).ok_or_else(|| {
            ToolError::internal("Bundled FFprobe/FFmpeg tools are unavailable for primary import.")
        })?;
        let next_order = u32::try_from(working.project.sources().len())
            .map_err(|_| ToolError::invalid("Too many sources in project."))?;
        let probed = tools
            .probe(path, next_order)
            .map_err(|e| ToolError::invalid(format!("Could not import primary video: {e}")))?;
        let canonical = probed.source.path.clone();
        if working
            .project
            .sources()
            .iter()
            .any(|s| s.path == canonical)
        {
            return Err(ToolError::conflict(
                "This primary video file is already in the project.",
            ));
        }
        let had_instances = !working.project.sequence_instances.is_empty();
        let normalize_seq = args["normalizeSequence"].as_bool().unwrap_or(false)
            || working.project.is_portrait_9x16()
            || had_instances;
        if normalize_seq && !had_instances {
            working.project.ensure_sequence_instances(&working.cuts);
        }
        let source = probed.source;
        let source_id = source.id;
        let dur_flicks = source.duration.0;
        let dur_ms =
            (dur_flicks as f64 * 1000.0 / crate::time::FLICKS_PER_SECOND as f64).round() as i64;
        let disp_w = source.display_width;
        let disp_h = source.display_height;
        let has_audio = source.has_audio;
        let display_path = source.display_path();

        working
            .project
            .add_source(source.clone())
            .map_err(|e| ToolError::invalid(format!("Could not add primary source: {e}")))?;
        working.cuts.add_source(&source).map_err(|e| {
            ToolError::invalid(format!("Could not initialize cuts for source: {e}"))
        })?;
        if normalize_seq {
            working
                .project
                .sequence_instances
                .push(crate::model::sequence::SequenceInstance {
                    id: format!("seq-{}", Uuid::now_v7()),
                    source_id,
                    start_flicks: 0,
                    end_flicks: dur_flicks,
                    role: None,
                    label: Some(label.clone()),
                });
        }
        working.validate().map_err(|e| {
            ToolError::invalid(format!("Invalid project after primary media import: {e}"))
        })?;
        *doc = working;

        let sid_str = source_id.as_uuid().to_string();
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision + 1,
                "role": "primary",
                "sourceId": sid_str,
                "mediaId": sid_str,
                "assetPath": canonical.to_string_lossy(),
                "displayPath": display_path,
                "label": label,
                "durationMs": dur_ms,
                "width": disp_w,
                "height": disp_h,
                "hasAudio": has_audio,
            }),
            mutated: true,
            undo_label: format!("Import clip: {label}"),
        });
    }

    let media_id = format!("med-{}", Uuid::now_v7());
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let canon_path =
        crate::settings::paths::canonicalize_portable(path).unwrap_or_else(|_| path.to_path_buf());
    let display_path = crate::settings::paths::normalize_display_path(&canon_path);
    let ext_lower = canon_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !working.conversation.is_object() {
        working.conversation = json!({});
    }
    let mut entry = json!({
        "mediaId": media_id,
        "assetPath": canon_path.to_string_lossy(),
        "displayPath": display_path,
        "role": role,
        "label": label,
        "sizeBytes": file_size,
        "importedAt": chrono::Utc::now().to_rfc3339(),
    });

    if role == "font" {
        let font_meta = crate::catalog::validators::validate_font_import_file(&canon_path)
            .map_err(ToolError::from)?;
        if let Some(map) = entry.as_object_mut() {
            map.insert("fontFamily".into(), json!(font_meta.primary_family));
            map.insert("faceCount".into(), json!(font_meta.face_count));
        }
    } else if role == "svg" || ((role == "vector" || role == "overlay") && ext_lower == "svg") {
        let svg_meta = crate::catalog::validators::validate_svg_import_file(&canon_path)
            .map_err(ToolError::from)?;
        if let Some(map) = entry.as_object_mut() {
            map.insert(
                "width".into(),
                json!(svg_meta.width.round().max(1.0) as u32),
            );
            map.insert(
                "height".into(),
                json!(svg_meta.height.round().max(1.0) as u32),
            );
            map.insert("hasAlpha".into(), json!(true));
        }
    } else if role == "lottie"
        || ((role == "vector" || role == "overlay")
            && (ext_lower == "json" || ext_lower == "lottie"))
    {
        let lottie_meta =
            crate::catalog::validators::validate_lottie_or_dotlottie_file(&canon_path)
                .map_err(ToolError::from)?;
        if let Some(map) = entry.as_object_mut() {
            map.insert("animationCount".into(), json!(lottie_meta.animation_count));
            map.insert(
                "isDotLottie".into(),
                json!(lottie_meta.is_dotlottie_archive),
            );
            map.insert("hasAlpha".into(), json!(true));
        }
    } else if matches!(role, "audio" | "music" | "sfx") {
        let tools_opt = resolve_media_tools_for_import(ctx);
        let ffprobe_override = tools_opt.as_ref().map(|t| t.ffprobe.as_path());
        let audio_meta =
            crate::catalog::validators::validate_audio_import_file(&canon_path, ffprobe_override)
                .map_err(ToolError::from)?;
        if let Some(map) = entry.as_object_mut() {
            map.insert(
                "durationMs".into(),
                json!((audio_meta.duration_sec * 1000.0).round() as i64),
            );
            map.insert("sampleRate".into(), json!(audio_meta.sample_rate));
            map.insert("channels".into(), json!(audio_meta.channels));
            map.insert("audioCodec".into(), json!(audio_meta.codec_name));
            if role == "music" {
                let ffmpeg_override = tools_opt.as_ref().map(|t| t.ffmpeg.as_path());
                if let Ok((beats, _)) = crate::audio::beats::analyze_audio_file_cached(
                    &canon_path,
                    ctx.cache_root,
                    ffmpeg_override,
                ) {
                    map.insert("bpm".into(), json!(beats.bpm));
                    map.insert("beatConfidence".into(), json!(beats.analysis_confidence));
                }
            }
        }
    } else {
        let is_raster_ext = matches!(ext_lower.as_str(), "png" | "jpg" | "jpeg" | "webp" | "pam");
        let raster_dims = if is_raster_ext {
            Some(
                crate::catalog::validators::validate_raster_image_file(&canon_path)
                    .map_err(ToolError::from)?,
            )
        } else {
            None
        };
        let probed_asset =
            resolve_media_tools_for_import(ctx).and_then(|t| t.probe_asset(path).ok());
        if let Some(map) = entry.as_object_mut() {
            if let Some(info) = probed_asset {
                if let Some(df) = info.duration_flicks {
                    let ms =
                        (df as f64 * 1000.0 / crate::time::FLICKS_PER_SECOND as f64).round() as i64;
                    map.insert("durationMs".into(), json!(ms));
                }
                if let Some(w) = info.width {
                    map.insert("width".into(), json!(w));
                }
                if let Some(h) = info.height {
                    map.insert("height".into(), json!(h));
                }
                if let Some(sr) = info.sample_rate {
                    map.insert("sampleRate".into(), json!(sr));
                }
                if let Some(ch) = info.channels {
                    map.insert("channels".into(), json!(ch));
                }
                map.insert("hasAlpha".into(), json!(info.has_alpha));
            } else if let Some((rw, rh)) = raster_dims {
                map.insert("width".into(), json!(rw));
                map.insert("height".into(), json!(rh));
            }
        }
    }
    if let Some(obj) = working.conversation.as_object_mut() {
        let list = obj
            .entry("importedMedia")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(arr) = list {
            arr.push(entry.clone());
        }
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid project after media import: {e}")))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "media": entry,
            "mediaId": media_id,
            "assetPath": canon_path.to_string_lossy(),
            "displayPath": display_path,
            "role": role,
        }),
        mutated: true,
        undo_label: format!("Import media: {label}"),
    })
}

fn add_broll_cutaway(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::overlay::{CutawayMode, KenBurnsMotion, OverlayFrameStyle};

    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let asset_path = if let Some(p) = args["assetPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        super::security::SandboxPolicy::from_env_or_os(false)
            .validate_asset_reference_path(p)
            .map_err(ToolError::from)?;
        p.to_string()
    } else if let Some(mid) = args["mediaId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        doc.conversation
            .get("importedMedia")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|item| item["mediaId"].as_str() == Some(mid))
                    .and_then(|item| item["assetPath"].as_str())
                    .map(str::to_string)
            })
            .ok_or_else(|| ToolError::not_found(format!("Unknown mediaId `{mid}`.")))?
    } else {
        return Err(ToolError::invalid(
            "Provide either `assetPath` or `mediaId` for `add_broll_cutaway`.",
        ));
    };

    let mode: CutawayMode = serde_json::from_value(args["mode"].clone()).map_err(|_| {
        ToolError::invalid("Invalid `mode` (`fullscreen`, `floating_card`, `split_top_bottom`).")
    })?;
    let frame_style: OverlayFrameStyle = match args.get("frameStyle") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|_| {
            ToolError::invalid(
                "Invalid `frameStyle` (`none`, `rounded_shadow`, `macos_window`, `phone_mockup`).",
            )
        })?,
        _ => match mode {
            CutawayMode::FloatingCard => OverlayFrameStyle::RoundedShadow,
            _ => OverlayFrameStyle::None,
        },
    };
    let ken_burns: Option<KenBurnsMotion> = match args.get("kenBurns") {
        Some(v) if !v.is_null() => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid `kenBurns`: {e}")))?,
        ),
        _ => None,
    };

    let is_vertical = doc.project.is_portrait_9x16();
    let (kind, x, y, width, height, corner_radius, shadow_opacity) = match mode {
        CutawayMode::Fullscreen | CutawayMode::Overlay => {
            (OverlayKind::Cutaway, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0)
        }
        CutawayMode::FloatingCard => {
            let (x, y, w, h) = if is_vertical {
                (0.09, 0.14, 0.82, 0.44)
            } else {
                (0.14, 0.10, 0.72, 0.76)
            };
            let radius = match frame_style {
                OverlayFrameStyle::PhoneMockup => 0.08,
                OverlayFrameStyle::None => 0.0,
                _ => 0.04,
            };
            (OverlayKind::FloatingCard, x, y, w, h, radius, 0.42)
        }
        CutawayMode::SplitTopBottom => {
            let (x, y, w, h) = if is_vertical {
                (0.0, 0.0, 1.0, 0.50)
            } else {
                (0.50, 0.0, 0.50, 1.0)
            };
            (OverlayKind::Cutaway, x, y, w, h, 0.0, 0.25)
        }
    };

    let track_index = parse_overlay_track_index(args)?.unwrap_or(0);
    let mute_overlay_audio = args["audioBehavior"].as_str().unwrap_or("mute_broll") != "mix";
    let id = format!("broll-{}", Uuid::now_v7());
    let overlay = MediaOverlay {
        id: id.clone(),
        source_id,
        asset_path,
        instance_id: None,
        kind,
        start_flicks: ms_to_flicks(args["startMs"].as_i64().unwrap_or(0)),
        end_flicks: ms_to_flicks(args["endMs"].as_i64().unwrap_or(0)),
        track_index,
        source_offset_flicks: ms_to_flicks(args["sourceOffsetMs"].as_i64().unwrap_or(0)),
        x,
        y,
        width,
        height,
        corner_radius,
        shadow_opacity,
        opacity: 1.0,
        fade_ms: args["fadeMs"].as_u64().unwrap_or(200) as u32,
        mute_overlay_audio,
        cutaway_mode: mode,
        frame_style,
        ken_burns,
        behind_subject: args["behindSubject"].as_bool().unwrap_or(false),
        graphic_asset_id: None,
        anchor: crate::model::overlay::GraphicAnchor::default(),
        scale: 1.0,
        rotation_deg: 0.0,
        source_in_ms: 0,
        source_out_ms: None,
        z_index: 0,
    };

    let mut working = doc.clone();
    if working.project.media_overlays.len() >= MAX_MEDIA_OVERLAYS {
        return Err(ToolError::conflict("Maximum media overlays reached."));
    }
    working.project.media_overlays.push(overlay.clone());
    working
        .project
        .media_overlays
        .sort_by_key(|o| (o.track_index, o.start_flicks));
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid B-roll cutaway: {e}")))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "id": id,
            "overlay": overlay
        }),
        mutated: true,
        undo_label: "Add B-roll cutaway".into(),
    })
}

fn set_clip_speed(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::speed::{ClipSpeedSegment, MAX_SPEED_SEGMENTS, SpeedAudioMode};

    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let start_ms = args["startMs"]
        .as_i64()
        .ok_or_else(|| ToolError::invalid("Missing required `startMs`."))?;
    let end_ms = args["endMs"]
        .as_i64()
        .ok_or_else(|| ToolError::invalid("Missing required `endMs`."))?;
    let rate = args["rate"]
        .as_f64()
        .ok_or_else(|| ToolError::invalid("Missing required `rate`."))?;
    let audio_mode: SpeedAudioMode = match args.get("audioMode") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|_| {
            ToolError::invalid("Invalid `audioMode` (`mute` or `pitch_preserved`).")
        })?,
        _ => SpeedAudioMode::Mute,
    };
    let ramp_ms = args["rampMs"].as_u64().unwrap_or(180) as u32;
    let explicit_id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let id = explicit_id
        .clone()
        .unwrap_or_else(|| format!("spd-{}", Uuid::now_v7()));

    let start_flicks = ms_to_flicks(start_ms);
    let raw_end_flicks = ms_to_flicks(end_ms);
    let src_dur_flicks = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == source_id)
        .map(|s| s.duration.0);
    let end_flicks = match src_dur_flicks {
        Some(dur) if raw_end_flicks > dur && raw_end_flicks <= dur + ms_to_flicks(5) => dur,
        _ => raw_end_flicks,
    };

    let seg = ClipSpeedSegment {
        id: id.clone(),
        source_id: source_id.clone(),
        start_flicks,
        end_flicks,
        rate,
        audio_mode,
        ramp_ms,
    };
    // Validate the requested segment bounds & rate upfront even when resetting to 1.0×
    seg.validate(doc.project.sources())
        .map_err(|e| ToolError::invalid(format!("Invalid speed segment: {e}")))?;

    let mut working = doc.clone();
    let min_rem_flicks = ms_to_flicks(20);
    let mut rebuilt = Vec::with_capacity(working.project.speed_segments.len() + 2);
    for existing in working.project.speed_segments.drain(..) {
        if existing.id == id {
            continue;
        }
        if existing.source_id != source_id
            || existing.end_flicks <= start_flicks
            || existing.start_flicks >= end_flicks
        {
            rebuilt.push(existing);
            continue;
        }
        // Trim/split existing overlapping segment on the same source around `[start_flicks, end_flicks)`
        if start_flicks - existing.start_flicks >= min_rem_flicks {
            let mut left = existing.clone();
            left.end_flicks = start_flicks;
            rebuilt.push(left);
        }
        if existing.end_flicks - end_flicks >= min_rem_flicks {
            let mut right = existing;
            right.id = format!("spd-{}", Uuid::now_v7());
            right.start_flicks = end_flicks;
            rebuilt.push(right);
        }
    }
    working.project.speed_segments = rebuilt;

    let is_reset_to_unity = explicit_id.is_none() && (rate - 1.0).abs() < 1e-6;
    if !is_reset_to_unity {
        if working.project.speed_segments.len() >= MAX_SPEED_SEGMENTS {
            return Err(ToolError::conflict("Maximum speed segments reached."));
        }
        working.project.speed_segments.push(seg.clone());
    }
    working
        .project
        .speed_segments
        .sort_by_key(|s| (s.source_id.clone(), s.start_flicks));
    working
        .validate()
        .map_err(|e| ToolError::invalid(format!("Invalid speed segment: {e}")))?;
    let mutated = working.project.speed_segments != doc.project.speed_segments;
    let rendered_ms =
        crate::cutlist::kept::RenderedTimelineClock::build(&working.project, &working.cuts)
            .map(|c| c.rendered_duration_ms.round() as i64)
            .ok();
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "id": id,
            "speedSegment": if is_reset_to_unity { Value::Null } else { json!(seg) },
            "renderedDurationMs": rendered_ms,
        }),
        mutated,
        undo_label: format!("Set clip speed {rate:.2}×"),
    })
}

fn delete_clip_speed(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing speed segment `id`."))?;
    let mut working = doc.clone();
    let before = working.project.speed_segments.len();
    working.project.speed_segments.retain(|s| s.id != id);
    let mutated = working.project.speed_segments.len() != before;
    if mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        *doc = working;
    }
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "deleted": mutated
        }),
        mutated,
        undo_label: "Remove speed ramp".into(),
    })
}

fn patch_clip_animation_schema() -> Value {
    let layer_props = json!({
        "index": { "type": "integer", "minimum": 0 },
        "name": { "type": "string" },
        "text": { "type": "string" },
        "color": { "type": "string" },
        "width": { "type": "number" },
        "height": { "type": "number" },
        "x": { "type": "number" },
        "y": { "type": "number" },
        "xOffset": { "type": "number" },
        "yOffset": { "type": "number" },
        "scale": { "type": "number" },
        "opacity": { "type": "number" },
        "rotation": { "type": "number" },
        "start": { "type": "number" },
        "end": { "type": "number" },
        "cornerRadius": { "type": "number" },
        "borderColor": { "type": ["string", "null"] },
        "borderWidth": { "type": "number" },
        "fontWeight": { "type": "integer" },
        "uppercase": { "type": "boolean" },
        "reveal": { "type": "string" }
    });
    let patch_props = json!({
        "title": { "type": "string" },
        "label": { "type": "string", "maxLength": 120 },
        "startMs": { "type": "integer", "minimum": 0 },
        "endMs": { "type": "integer", "minimum": 1 },
        "accentColor": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
        "backdropColor": { "type": "string", "pattern": "^#[0-9a-fA-F]{6}$" },
        "text": { "type": "string" },
        "xOffset": { "type": "number" },
        "yOffset": { "type": "number" },
        "eventsMs": {
            "type": "object",
            "additionalProperties": { "type": "integer", "minimum": 0, "maximum": 300000 }
        },
        "layers": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": layer_props
            }
        }
    });
    json!({
        "type": "object",
        "required": ["animationId", "patch"],
        "properties": {
            "animationId": { "type": "string", "description": "Stable animation ID from get_project_state / apply_animation_template / get_editor_context." },
            "patch": {
                "type": "object",
                "properties": patch_props
            }
        },
        "additionalProperties": false
    })
}

pub(crate) fn patch_clip_animation(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::animation::{MotionRevealMode, Primitive};

    let anim_id = args["animationId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("Missing non-empty `animationId`."))?;
    let patch = args["patch"]
        .as_object()
        .ok_or_else(|| ToolError::invalid("Missing object `patch`."))?;

    let mut working = doc.clone();
    let idx = working
        .project
        .animations
        .iter()
        .position(|a| a.stable_id() == anim_id || a.label.as_deref() == Some(anim_id))
        .ok_or_else(|| ToolError::not_found(format!("Animation `{anim_id}` not found.")))?;

    let source_dur = working
        .project
        .sources()
        .iter()
        .find(|s| s.id == working.project.animations[idx].scope.source)
        .map(|s| s.duration.0)
        .ok_or_else(|| ToolError::not_found("Animation source not found."))?;

    let anim = &mut working.project.animations[idx];
    let stable_id = anim.ensure_id();

    if let Some(title) = patch.get("title").and_then(Value::as_str) {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            anim.scene.title = trimmed.to_string();
        }
    }
    if let Some(label) = patch.get("label").and_then(Value::as_str) {
        let trimmed = label.trim();
        anim.label = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(start_ms) = patch.get("startMs").and_then(Value::as_i64) {
        anim.scope.start = ms_to_flicks(start_ms);
    }
    if let Some(end_ms) = patch.get("endMs").and_then(Value::as_i64) {
        anim.scope.end = ms_to_flicks(end_ms);
    }
    if anim.scope.start < 0 || anim.scope.end <= anim.scope.start || anim.scope.end > source_dur {
        return Err(ToolError::invalid(
            "Patched animation startMs/endMs falls outside source duration.",
        ));
    }
    if let Some(accent) = patch.get("accentColor").and_then(Value::as_str) {
        for layer in &mut anim.scene.layers {
            let lower = layer.name.to_ascii_lowercase();
            if lower.contains("accent")
                || lower.contains("badge")
                || lower.contains("rule")
                || lower.contains("pill")
                || layer.color.eq_ignore_ascii_case("#ff5500")
            {
                layer.color = accent.to_string();
            }
        }
    }
    if let Some(bg) = patch.get("backdropColor").and_then(Value::as_str) {
        for layer in &mut anim.scene.layers {
            let lower = layer.name.to_ascii_lowercase();
            if lower.contains("card") || lower.contains("bg") || lower.contains("backdrop") {
                layer.color = bg.to_string();
            }
        }
    }
    if let Some(text) = patch.get("text").and_then(Value::as_str)
        && let Some(layer) = anim
            .scene
            .layers
            .iter_mut()
            .find(|l| l.kind == Primitive::Text)
    {
        layer.text = text.to_string();
    }
    if let Some(dx) = patch.get("xOffset").and_then(Value::as_f64) {
        for layer in &mut anim.scene.layers {
            for key in &mut layer.keys {
                key.x = (key.x + dx).clamp(0.0, 1.0);
            }
        }
    }
    if let Some(dy) = patch.get("yOffset").and_then(Value::as_f64) {
        for layer in &mut anim.scene.layers {
            for key in &mut layer.keys {
                key.y = (key.y + dy).clamp(0.0, 1.0);
            }
        }
    }
    if let Some(ev_obj) = patch.get("eventsMs").and_then(Value::as_object) {
        for (k, v) in ev_obj {
            let ms = v.as_u64().ok_or_else(|| {
                ToolError::invalid("`eventsMs` values must be non-negative integers.")
            })?;
            if ms > 300_000 {
                return Err(ToolError::invalid("`eventsMs` timestamp exceeds 300000ms."));
            }
            anim.events_ms.insert(k.clone(), ms as u32);
        }
    }
    if let Some(layer_patches) = patch.get("layers").and_then(Value::as_array) {
        for lp in layer_patches {
            let Some(lp_obj) = lp.as_object() else {
                return Err(ToolError::invalid("Each layer patch must be an object."));
            };
            let target_idx = if let Some(i) = lp_obj.get("index").and_then(Value::as_u64) {
                let i = i as usize;
                if i >= anim.scene.layers.len() {
                    return Err(ToolError::not_found(format!(
                        "Layer index {i} out of range."
                    )));
                }
                i
            } else if let Some(name) = lp_obj.get("name").and_then(Value::as_str) {
                anim.scene
                    .layers
                    .iter()
                    .position(|l| l.name == name)
                    .ok_or_else(|| ToolError::not_found(format!("Layer `{name}` not found.")))?
            } else {
                return Err(ToolError::invalid(
                    "Each layer patch requires `index` or `name`.",
                ));
            };
            let layer = &mut anim.scene.layers[target_idx];
            if let Some(v) = lp_obj.get("text").and_then(Value::as_str) {
                layer.text = v.to_string();
            }
            if let Some(v) = lp_obj.get("color").and_then(Value::as_str) {
                layer.color = v.to_string();
            }
            if let Some(v) = lp_obj.get("width").and_then(Value::as_f64) {
                layer.width = v;
            }
            if let Some(v) = lp_obj.get("height").and_then(Value::as_f64) {
                layer.height = v;
            }
            if let Some(v) = lp_obj.get("start").and_then(Value::as_f64) {
                layer.start = v;
            }
            if let Some(v) = lp_obj.get("end").and_then(Value::as_f64) {
                layer.end = v;
            }
            if let Some(v) = lp_obj.get("x").and_then(Value::as_f64) {
                let delta = layer.keys.first().map(|k| v - k.x).unwrap_or(0.0);
                for key in &mut layer.keys {
                    key.x = (key.x + delta).clamp(0.0, 1.0);
                }
            }
            if let Some(v) = lp_obj.get("y").and_then(Value::as_f64) {
                let delta = layer.keys.first().map(|k| v - k.y).unwrap_or(0.0);
                for key in &mut layer.keys {
                    key.y = (key.y + delta).clamp(0.0, 1.0);
                }
            }
            if let Some(dx) = lp_obj.get("xOffset").and_then(Value::as_f64) {
                for key in &mut layer.keys {
                    key.x = (key.x + dx).clamp(0.0, 1.0);
                }
            }
            if let Some(dy) = lp_obj.get("yOffset").and_then(Value::as_f64) {
                for key in &mut layer.keys {
                    key.y = (key.y + dy).clamp(0.0, 1.0);
                }
            }
            if let Some(v) = lp_obj.get("scale").and_then(Value::as_f64) {
                for key in &mut layer.keys {
                    key.scale = v;
                }
            }
            if let Some(v) = lp_obj.get("opacity").and_then(Value::as_f64) {
                for key in &mut layer.keys {
                    key.opacity = v.clamp(0.0, 1.0);
                }
            }
            if let Some(v) = lp_obj.get("rotation").and_then(Value::as_f64) {
                for key in &mut layer.keys {
                    key.rotation = v;
                }
            }
            if let Some(v) = lp_obj.get("cornerRadius").and_then(Value::as_f64) {
                layer.corner_radius = v as f32;
            }
            if let Some(v) = lp_obj.get("borderColor") {
                layer.border_color = v.as_str().map(str::to_string);
            }
            if let Some(v) = lp_obj.get("borderWidth").and_then(Value::as_f64) {
                layer.border_width = v as f32;
            }
            if let Some(v) = lp_obj.get("fontWeight").and_then(Value::as_u64) {
                layer.font_weight = v as u16;
            }
            if let Some(v) = lp_obj.get("uppercase").and_then(Value::as_bool) {
                layer.uppercase = v;
            }
            if let Some(v) = lp_obj.get("reveal") {
                layer.reveal = serde_json::from_value::<MotionRevealMode>(v.clone())
                    .map_err(|e| ToolError::invalid(format!("Invalid reveal mode: {e}")))?;
            }
        }
    }

    let dur_sec = (anim.scope.end - anim.scope.start) as f64 / FLICKS_PER_SECOND as f64;
    anim.scene
        .validate(dur_sec, anim.image.is_some())
        .map_err(|e| ToolError::invalid(format!("Patched animation invalid: {e}")))?;
    let title = anim.scene.title.clone();
    let label = anim.display_label();
    let layer_count = anim.scene.layers.len();
    working.project.animations.sort_by_key(|a| a.scope);
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "id": stable_id,
            "label": label,
            "title": title,
            "layerCount": layer_count
        }),
        mutated: true,
        undo_label: format!("Patch animation: {label}"),
    })
}

fn add_freeze_frame(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::slate::{FreezeFrameHold, FreezeFramePosition, MAX_FREEZE_FRAMES};

    let source_id = resolve_source_id(doc, args["sourceId"].as_str())?;
    let at_ms = args["atMs"]
        .as_i64()
        .ok_or_else(|| ToolError::invalid("Missing required `atMs`."))?;
    let duration_ms = args["durationMs"]
        .as_u64()
        .ok_or_else(|| ToolError::invalid("Missing required `durationMs`."))?
        as u32;
    let position: FreezeFramePosition = match args.get("position") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|_| ToolError::invalid("Invalid `position` (`inline` or `end`)."))?,
        _ => FreezeFramePosition::Inline,
    };
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("frz-{}", Uuid::now_v7()));

    let hold = FreezeFrameHold {
        id,
        source_id,
        at_ms,
        duration_ms,
        position,
    };
    let mut working = doc.clone();
    if working.project.freeze_frames.len() >= MAX_FREEZE_FRAMES {
        return Err(ToolError::conflict("Maximum freeze frames reached."));
    }
    working.project.freeze_frames.push(hold.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "freezeFrame": hold
        }),
        mutated: true,
        undo_label: "Add freeze-frame hold".into(),
    })
}

fn update_freeze_frame(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::slate::FreezeFramePosition;

    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing freeze frame `id`."))?;
    let mut working = doc.clone();
    let Some(hold) = working
        .project
        .freeze_frames
        .iter_mut()
        .find(|f| f.id == id)
    else {
        return Err(ToolError::not_found(format!(
            "Freeze frame `{id}` not found."
        )));
    };
    if let Some(at_ms) = args["atMs"].as_i64() {
        hold.at_ms = at_ms;
    }
    if let Some(dur) = args["durationMs"].as_u64() {
        hold.duration_ms = dur as u32;
    }
    if let Some(pos_val) = args.get("position")
        && !pos_val.is_null()
    {
        hold.position = serde_json::from_value::<FreezeFramePosition>(pos_val.clone())
            .map_err(|_| ToolError::invalid("Invalid `position` (`inline` or `end`)."))?;
    }
    let updated = hold.clone();
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "freezeFrame": updated
        }),
        mutated: true,
        undo_label: "Update freeze-frame hold".into(),
    })
}

fn delete_freeze_frame(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing freeze frame `id`."))?;
    let mut working = doc.clone();
    let before = working.project.freeze_frames.len();
    working.project.freeze_frames.retain(|f| f.id != id);
    if working.project.freeze_frames.len() == before {
        return Err(ToolError::not_found(format!(
            "Freeze frame `{id}` not found."
        )));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id
        }),
        mutated: true,
        undo_label: "Remove freeze-frame hold".into(),
    })
}

fn add_slate_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::slate::{MAX_SLATE_CLIPS, SlateClip, SlatePosition};

    let position: SlatePosition = serde_json::from_value(args["position"].clone())
        .map_err(|_| ToolError::invalid("Invalid `position` (`start` or `end`)."))?;
    let duration_ms = args["durationMs"]
        .as_u64()
        .ok_or_else(|| ToolError::invalid("Missing required `durationMs`."))?
        as u32;
    let id = args["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("slt-{}", Uuid::now_v7()));
    let slate = SlateClip {
        id,
        position,
        duration_ms,
        background_hex: args["backgroundHex"]
            .as_str()
            .unwrap_or("#141416")
            .to_string(),
        gradient_end_hex: args["gradientEndHex"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        title: args["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        subtitle: args["subtitle"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        accent_hex: args["accentHex"].as_str().unwrap_or("#FF5500").to_string(),
    };
    let mut working = doc.clone();
    if working.project.slate_clips.len() >= MAX_SLATE_CLIPS {
        return Err(ToolError::conflict("Maximum slate clips reached."));
    }
    working.project.slate_clips.push(slate.clone());
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "slateClip": slate
        }),
        mutated: true,
        undo_label: "Add branded slate clip".into(),
    })
}

fn update_slate_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::slate::SlatePosition;

    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing slate clip `id`."))?;
    let mut working = doc.clone();
    let Some(slate) = working.project.slate_clips.iter_mut().find(|s| s.id == id) else {
        return Err(ToolError::not_found(format!(
            "Slate clip `{id}` not found."
        )));
    };
    if let Some(pos_val) = args.get("position")
        && !pos_val.is_null()
    {
        slate.position = serde_json::from_value::<SlatePosition>(pos_val.clone())
            .map_err(|_| ToolError::invalid("Invalid `position` (`start` or `end`)."))?;
    }
    if let Some(dur) = args["durationMs"].as_u64() {
        slate.duration_ms = dur as u32;
    }
    if let Some(bg) = args["backgroundHex"].as_str() {
        slate.background_hex = bg.to_string();
    }
    if let Some(val) = args.get("gradientEndHex") {
        slate.gradient_end_hex = val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(val) = args.get("title") {
        slate.title = val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(val) = args.get("subtitle") {
        slate.subtitle = val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(acc) = args["accentHex"].as_str() {
        slate.accent_hex = acc.to_string();
    }
    let updated = slate.clone();
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "slateClip": updated
        }),
        mutated: true,
        undo_label: "Update branded slate clip".into(),
    })
}

fn delete_slate_clip(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let id = args["id"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing slate clip `id`."))?;
    let mut working = doc.clone();
    let before = working.project.slate_clips.len();
    working.project.slate_clips.retain(|s| s.id != id);
    if working.project.slate_clips.len() == before {
        return Err(ToolError::not_found(format!(
            "Slate clip `{id}` not found."
        )));
    }
    working
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "deletedId": id
        }),
        mutated: true,
        undo_label: "Remove branded slate clip".into(),
    })
}

fn list_clip_transforms(
    doc: &Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let filter_sid = args
        .get("sourceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let items: Vec<_> = doc
        .project
        .clip_transforms
        .iter()
        .filter(|t| filter_sid.is_none_or(|sid| t.source_id == sid))
        .collect();
    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "count": items.len(),
            "clipTransforms": items,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn set_clip_transform(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    use crate::model::transform::{MAX_CLIP_TRANSFORMS, V1ClipTransform};

    let source_id = resolve_source_id(doc, args.get("sourceId").and_then(Value::as_str))?;
    let instance_id = args
        .get("instanceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let req_span = instance_id
        .as_deref()
        .and_then(crate::model::transform::parse_span_instance_id);
    let matches_same_slot = |t: &V1ClipTransform| -> bool {
        if t.source_id != source_id {
            return false;
        }
        if t.instance_id == instance_id {
            return true;
        }
        if let (Some((req_s, req_e)), Some((ex_s, ex_e))) = (
            req_span,
            t.instance_id
                .as_deref()
                .and_then(crate::model::transform::parse_span_instance_id),
        ) {
            return ex_s < req_e && ex_e > req_s;
        }
        false
    };

    let mut working = doc.clone();
    let existing = working
        .project
        .clip_transforms
        .iter()
        .find(|t| matches_same_slot(t))
        .cloned()
        .unwrap_or_else(|| V1ClipTransform::identity(source_id.clone(), instance_id.clone()));

    let read_num = |key: &str, fallback: f64| -> ToolResult<f64> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(fallback),
            Some(v) => v
                .as_f64()
                .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a finite number."))),
        }
    };

    let updated = V1ClipTransform {
        source_id: source_id.clone(),
        instance_id: instance_id.clone(),
        scale: read_num("scale", existing.scale)?,
        x: read_num("x", existing.x)?,
        y: read_num("y", existing.y)?,
        rotation_degrees: read_num("rotationDegrees", existing.rotation_degrees)?,
        opacity: read_num("opacity", existing.opacity)?,
    };
    updated
        .validate(working.project.sources())
        .map_err(|e| ToolError::invalid(format!("Invalid clip transform: {e}")))?;

    let before = working.project.clip_transforms.clone();
    working
        .project
        .clip_transforms
        .retain(|t| !matches_same_slot(t));
    if !updated.is_identity() {
        if working.project.clip_transforms.len() >= MAX_CLIP_TRANSFORMS {
            return Err(ToolError::conflict("Maximum clip transforms reached."));
        }
        working.project.clip_transforms.push(updated.clone());
        working
            .project
            .clip_transforms
            .sort_by(|a, b| (&a.source_id, &a.instance_id).cmp(&(&b.source_id, &b.instance_id)));
    }
    let mutated = working.project.clip_transforms != before;
    if mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(format!("Invalid clip transform state: {e}")))?;
        *doc = working;
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "clipTransform": updated,
        }),
        mutated,
        undo_label: "Adjust clip transform".into(),
    })
}

fn reset_clip_transform(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let source_id = resolve_source_id(doc, args.get("sourceId").and_then(Value::as_str))?;
    let instance_id = args
        .get("instanceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let req_span = instance_id
        .as_deref()
        .and_then(crate::model::transform::parse_span_instance_id);
    let mut working = doc.clone();
    let before = working.project.clip_transforms.len();
    working
        .project
        .clip_transforms
        .retain(|t| match &instance_id {
            Some(inst) => {
                if t.source_id != source_id {
                    return true;
                }
                if t.instance_id.as_deref() == Some(inst.as_str()) {
                    return false;
                }
                if let (Some((req_s, req_e)), Some((ex_s, ex_e))) = (
                    req_span,
                    t.instance_id
                        .as_deref()
                        .and_then(crate::model::transform::parse_span_instance_id),
                ) && ex_s < req_e
                    && ex_e > req_s
                {
                    return false;
                }
                true
            }
            None => t.source_id != source_id,
        });
    let mutated = working.project.clip_transforms.len() != before;
    if mutated {
        working
            .validate()
            .map_err(|e| ToolError::invalid(e.to_string()))?;
        *doc = working;
    }
    Ok(ToolOutcome {
        payload: json!({
            "revision": if mutated { current_revision + 1 } else { current_revision },
            "reset": mutated,
            "sourceId": source_id,
            "instanceId": instance_id,
        }),
        mutated,
        undo_label: "Reset clip transform".into(),
    })
}

fn synthesize_procedural_sfx_tool(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &super::ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("synthesize")
        .trim();
    if action == "list_presets" {
        return Ok(ToolOutcome {
            payload: json!({
                "revision": current_revision,
                "presets": crate::audio::proc_sfx::built_in_procedural_presets(),
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }
    if action != "synthesize" {
        return Err(ToolError::invalid(
            "Invalid `action` (`list_presets` or `synthesize`).",
        ));
    }

    let dur_override = match args.get("durationMs").and_then(Value::as_i64) {
        Some(v)
            if (i64::from(crate::audio::proc_sfx::MIN_PROC_SFX_DURATION_MS)
                ..=i64::from(crate::audio::proc_sfx::MAX_PROC_SFX_DURATION_MS))
                .contains(&v) =>
        {
            Some(v as u32)
        }
        Some(_) => {
            return Err(ToolError::invalid(
                "`durationMs` must be within 20..=15000 (15.0s max).",
            ));
        }
        None => None,
    };
    let seed_override = args.get("seed").and_then(Value::as_u64);

    let recipe = if let Some(rec_val) = args.get("recipe").filter(|v| !v.is_null()) {
        let mut parsed: crate::audio::proc_sfx::ProceduralSfxRecipe =
            serde_json::from_value(rec_val.clone())
                .map_err(|e| ToolError::invalid(format!("Invalid `recipe`: {e}")))?;
        if let Some(d) = dur_override {
            parsed.duration_ms = d;
        }
        if let Some(s) = seed_override {
            parsed.seed = s;
        }
        parsed
    } else if let Some(preset_id) = args
        .get("presetId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        crate::audio::proc_sfx::build_procedural_preset(preset_id, dur_override, seed_override)
            .ok_or_else(|| {
                ToolError::not_found(format!("Unknown procedural preset `{preset_id}`."))
            })?
    } else {
        return Err(ToolError::invalid(
            "Provide either `presetId` or `recipe` for `synthesize_procedural_sfx`.",
        ));
    };
    recipe
        .validate()
        .map_err(|e| ToolError::invalid(e.to_string()))?;

    let cache = ctx
        .cache_root
        .map(std::path::Path::to_path_buf)
        .or_else(super::default_cache_root)
        .unwrap_or_else(std::env::temp_dir);
    let ffmpeg_opt = super::delivery::locate_bundled_ffmpeg(ctx)
        .ok()
        .or_else(|| super::delivery::find_helper_binary(ctx, "ffmpeg"));
    let cached = crate::audio::proc_sfx::ensure_cached_procedural_sfx(
        &recipe,
        &cache,
        ffmpeg_opt.as_deref(),
    )
    .map_err(ToolError::invalid)?;

    if args.get("placeOnTimeline").and_then(Value::as_bool) == Some(true) {
        let mut add_args = serde_json::Map::new();
        add_args.insert("kind".into(), json!("sfx"));
        add_args.insert(
            "proceduralRecipe".into(),
            serde_json::to_value(&recipe).map_err(|e| ToolError::internal(e.to_string()))?,
        );
        let default_title = recipe
            .preset_id
            .clone()
            .unwrap_or_else(|| "Procedural SFX".into());
        add_args.insert(
            "title".into(),
            json!(
                args.get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&default_title)
            ),
        );
        for key in [
            "id",
            "label",
            "startMs",
            "gainDb",
            "underVoiceoverDb",
            "anchor",
        ] {
            if let Some(v) = args.get(key) {
                add_args.insert(key.into(), v.clone());
            }
        }
        let mut out = add_audio_clip(doc, current_revision, &Value::Object(add_args), ctx)?;
        if let Some(obj) = out.payload.as_object_mut() {
            obj.insert("synthesized".into(), json!(cached));
        }
        out.undo_label = format!("Add procedural SFX: {default_title}");
        return Ok(out);
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "synthesized": cached,
            "recipe": recipe,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn manage_creative_packs_tool(current_revision: u64, args: &Value) -> ToolResult<ToolOutcome> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim();
    match action {
        "list" => {
            let packs = crate::catalog::packs_download::list_creative_pack_statuses(None)
                .map_err(ToolError::internal)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "packs": packs,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "install" => {
            let pack_id = args
                .get("packId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::invalid("Missing required `packId`."))?;
            let status = crate::catalog::packs_download::install_creative_pack(pack_id, None, None)
                .map_err(ToolError::invalid)?;
            Ok(ToolOutcome {
                payload: json!({
                    "revision": current_revision,
                    "pack": status,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        _ => Err(ToolError::invalid(
            "Invalid `action` (`list` or `install`).",
        )),
    }
}
