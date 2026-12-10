//! Unified 25-Template Vertical `9:16` (`1080×1920`) Parameterized Motion Template Library (`GFX-06` & `CRE-08c`).
//!
//! Unifies:
//! - **8 Tier 0 Native `MotionScene` v2 presets (`native.*` / `tpl.*`):** Zero-browser pure-Rust
//!   `cosmic-text` + `tiny-skia` vector compositions (`< 250 ms`, 100% offline).
//! - **17 Tier 1 Audited Apache-2.0 `HyperFrames` `1080×1920` compositions (`hf.*`):** Bundled under
//!   `resources/hyperframes-templates/<dir>/` (with compile-time embedded fallbacks), using localized
//!   `SIL OFL-1.1` `ugli-fonts.css`, `Intl.Segmenter` grapheme/word kinetic typography, zero external URLs,
//!   zero wall-clock timers, and zero third-party brand logos.

use super::adapter::{GraphicsError, MotionTemplateSummary};
use crate::model::{
    animation::{
        AnimationLayoutContext, AnimationPlacement, AnimationTemplateId, AnimationTemplateParams,
        build_animation_template_with_params,
    },
    graphic::{
        AlphaChannelMode, GraphicAsset, GraphicKind, GraphicParameterManifest,
        GraphicParameterSpec, GraphicParameterType, GraphicRenderState, GraphicSourceFormat,
        GraphicsEngineId, inject_duration_into_hyperframes_html,
    },
    source::Source,
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct EmbeddedHfTemplate {
    id: &'static str,
    dir_name: &'static str,
    manifest_json: &'static str,
    index_html: &'static str,
}

const EMBEDDED_HF_TEMPLATES: &[EmbeddedHfTemplate] = &[
    EmbeddedHfTemplate {
        id: "hf.metric_counter_card",
        dir_name: "metric-counter-card",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/metric-counter-card/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/metric-counter-card/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.bar_chart_race_9x16",
        dir_name: "bar-chart-race-9x16",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/bar-chart-race-9x16/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/bar-chart-race-9x16/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.comparison_vs_split",
        dir_name: "comparison-vs-split",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/comparison-vs-split/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/comparison-vs-split/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.glass_quote_callout",
        dir_name: "glass-quote-callout",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/glass-quote-callout/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/glass-quote-callout/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.chat_bubble_reveal",
        dir_name: "chat-bubble-reveal",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/chat-bubble-reveal/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/chat-bubble-reveal/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.lower_third_creator",
        dir_name: "lower-third-creator",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/lower-third-creator/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/lower-third-creator/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.step_timeline_card",
        dir_name: "step-timeline-card",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/step-timeline-card/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/step-timeline-card/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.app_screen_tilt_3d",
        dir_name: "app-screen-tilt-3d",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/app-screen-tilt-3d/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/app-screen-tilt-3d/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.social_subscribe_cta",
        dir_name: "social-subscribe-cta",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/social-subscribe-cta/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/social-subscribe-cta/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.before_after_metric",
        dir_name: "before-after-metric",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/before-after-metric/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/before-after-metric/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.code_snippet_type",
        dir_name: "code-snippet-type",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/code-snippet-type/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/code-snippet-type/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.kinetic_hook_stack",
        dir_name: "kinetic-hook-stack",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/kinetic-hook-stack/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/kinetic-hook-stack/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.word_stagger_reveal",
        dir_name: "word-stagger-reveal",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/word-stagger-reveal/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/word-stagger-reveal/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.character_stagger_pop",
        dir_name: "character-stagger-pop",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/character-stagger-pop/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/character-stagger-pop/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.blur_mask_headline",
        dir_name: "blur-mask-headline",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/blur-mask-headline/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/blur-mask-headline/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.highlight_marker_sweep",
        dir_name: "highlight-marker-sweep",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/highlight-marker-sweep/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/highlight-marker-sweep/index.html"
        ),
    },
    EmbeddedHfTemplate {
        id: "hf.animated_number_ring",
        dir_name: "animated-number-ring",
        manifest_json: include_str!(
            "../../../resources/hyperframes-templates/animated-number-ring/manifest.json"
        ),
        index_html: include_str!(
            "../../../resources/hyperframes-templates/animated-number-ring/index.html"
        ),
    },
];

fn make_str_param(
    id: &str,
    label: &str,
    default_val: &str,
    max_len: usize,
    group: &str,
) -> GraphicParameterSpec {
    GraphicParameterSpec {
        id: id.into(),
        label: label.into(),
        param_type: GraphicParameterType::String,
        value: json!(default_val),
        default: Some(json!(default_val)),
        group: Some(group.into()),
        max_length: Some(max_len),
        min: None,
        max: None,
        step: None,
        unit: None,
        allowed_fonts: Vec::new(),
        options: Vec::new(),
        accept_kinds: Vec::new(),
        optional: false,
    }
}

fn make_num_param(
    id: &str,
    label: &str,
    default_val: f64,
    min: f64,
    max: f64,
    group: &str,
) -> GraphicParameterSpec {
    GraphicParameterSpec {
        id: id.into(),
        label: label.into(),
        param_type: GraphicParameterType::Number,
        value: json!(default_val),
        default: Some(json!(default_val)),
        group: Some(group.into()),
        max_length: None,
        min: Some(min),
        max: Some(max),
        step: Some(1.0),
        unit: None,
        allowed_fonts: Vec::new(),
        options: Vec::new(),
        accept_kinds: Vec::new(),
        optional: false,
    }
}

fn make_color_param(id: &str, label: &str, hex: &str) -> GraphicParameterSpec {
    GraphicParameterSpec {
        id: id.into(),
        label: label.into(),
        param_type: GraphicParameterType::Color,
        value: json!(hex),
        default: Some(json!(hex)),
        group: Some("Style".into()),
        max_length: None,
        min: None,
        max: None,
        step: None,
        unit: None,
        allowed_fonts: Vec::new(),
        options: Vec::new(),
        accept_kinds: Vec::new(),
        optional: false,
    }
}

/// Returns the 8 Tier 0 Native `MotionScene` v2 `9:16` (`1080×1920`) templates (`native.*`).
pub fn builtin_native_motion_templates() -> Vec<MotionTemplateSummary> {
    vec![
        MotionTemplateSummary {
            id: "native.lower_third".into(),
            name: "Clean Identity Lower Third".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "identity".into(),
            description: "Zero-browser pure-Rust 9:16 speaker identity lower third with spring slide-in.".into(),
            default_duration_ms: 3500,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Speaker Name", "Alex Rivera", 48, "Content"),
                    make_str_param("subtitle", "Role / Company", "Founder · Example Co.", 64, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["lower_third".into(), "name".into(), "speaker".into(), "identity".into(), "native".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.step_badge".into(),
            name: "Numbered Step Badge".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "educational".into(),
            description: "Crisp numbered tutorial chapter & step callout pill rendered natively in Rust.".into(),
            default_duration_ms: 3000,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Step Title", "Step 1 · Clean Cut Spine", 56, "Content"),
                    make_str_param("subtitle", "Detail", "Remove silences & fillers first", 72, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["step".into(), "badge".into(), "number".into(), "tutorial".into(), "native".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.chapter_card".into(),
            name: "Section Chapter Card".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "structure".into(),
            description: "Bold section divider card for structured multi-part short-form explainers.".into(),
            default_duration_ms: 2500,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Chapter Title", "PART 02 · ARCHITECTURE", 56, "Content"),
                    make_str_param("subtitle", "Chapter Subline", "How local AI stays under 150 MB", 72, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["chapter".into(), "section".into(), "divider".into(), "card".into(), "native".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.hook_title_card".into(),
            name: "Bold 9:16 Hook Banner".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "hook".into(),
            description: "High-retention 9:16 opening hook banner with eyebrow pill and spring pop.".into(),
            default_duration_ms: 2800,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("eyebrow", "Eyebrow Pill", "NEW WORKFLOW", 32, "Content"),
                    make_str_param("title", "Hook Headline", "3× Faster Reel Editing", 64, "Content"),
                    make_str_param("subtitle", "Supporting Line", "100% offline on Mac, Windows & Linux", 72, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["hook".into(), "banner".into(), "opening".into(), "headline".into(), "viral".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.big_stat_counter".into(),
            name: "Big SaaS Metric Stat Card".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "data".into(),
            description: "Pure-Rust animated KPI counter card with landing highlight and subcaption.".into(),
            default_duration_ms: 3200,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Metric Title", "REVENUE GROWTH", 48, "Content"),
                    make_num_param("from", "Start Value", 0.0, -1_000_000.0, 10_000_000.0, "Metric"),
                    make_num_param("to", "Target Value", 300.0, -1_000_000.0, 10_000_000.0, "Metric"),
                    make_str_param("suffix", "Suffix", "%", 16, "Metric"),
                    make_str_param("caption", "Caption", "Year-over-year creator retention", 72, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["stat".into(), "metric".into(), "kpi".into(), "counter".into(), "number".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.vs_comparison_card".into(),
            name: "Before vs After Comparison Card".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "comparison".into(),
            description: "Pure-Rust side-by-side Before vs After comparison card optimized for 9:16 safe zones.".into(),
            default_duration_ms: 3800,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Comparison Headline", "Manual vs Agentic", 56, "Content"),
                    make_str_param("leftLabel", "Left Header", "BEFORE", 24, "Comparison"),
                    make_str_param("leftText", "Left Value", "4h Timeline Scrubbing", 40, "Comparison"),
                    make_str_param("rightLabel", "Right Header", "AFTER", 24, "Comparison"),
                    make_str_param("rightText", "Right Value", "3m One-Prompt Edit", 40, "Comparison"),
                    make_color_param("accentColor", "Accent Color", "#22C55E"),
                ],
            },
            tags: vec!["vs".into(), "comparison".into(), "before".into(), "after".into(), "native".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.prompt_command_bar".into(),
            name: "AI Prompt / CLI Command Bar".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "tech".into(),
            description: "Sleek Obsidian command bar showcasing an AI prompt, slash command, or CLI snippet.".into(),
            default_duration_ms: 3400,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "Prompt / Command", "/edit punchy launch reel + captions", 68, "Content"),
                    make_str_param("subtitle", "Hint Label", "Ugli Core MCP · Zero Cloud Upload", 56, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["prompt".into(), "cli".into(), "command".into(), "ai".into(), "tech".into()],
            license: "Ugli-Owned".into(),
        },
        MotionTemplateSummary {
            id: "native.social_cta_endcard".into(),
            name: "Follow & Subscribe CTA Endcard".into(),
            engine: GraphicsEngineId::UgliNative,
            category: "cta".into(),
            description: "Pure-Rust closing call-to-action card with handle pill and Pulp accent.".into(),
            default_duration_ms: 3000,
            width: 1080,
            height: 1920,
            manifest: GraphicParameterManifest {
                schema_version: 1,
                parameters: vec![
                    make_str_param("title", "CTA Headline", "Follow for Daily Builds", 56, "Content"),
                    GraphicParameterSpec {
                        optional: true,
                        ..make_str_param("handle", "Creator Handle", "", 36, "Content")
                    },
                    make_str_param("subtitle", "Subline", "Save this Reel for your next launch", 64, "Content"),
                    make_color_param("accentColor", "Accent Color", "#FF5500"),
                ],
            },
            tags: vec!["cta".into(), "follow".into(), "subscribe".into(), "outro".into(), "endcard".into()],
            license: "Ugli-Owned".into(),
        },
    ]
}

/// Returns the 17 Tier 1 Audited Apache-2.0 `HyperFrames` `1080×1920` (`9:16`) templates (`hf.*`).
pub fn builtin_hyperframes_motion_templates() -> Vec<MotionTemplateSummary> {
    let mut list = Vec::with_capacity(EMBEDDED_HF_TEMPLATES.len());
    for entry in EMBEDDED_HF_TEMPLATES {
        let raw: Value = serde_json::from_str(entry.manifest_json)
            .expect("built-in HyperFrames manifest.json must be valid JSON");
        let params: Vec<GraphicParameterSpec> = serde_json::from_value(raw["parameters"].clone())
            .expect("built-in HyperFrames manifest parameters must parse");
        let manifest = GraphicParameterManifest {
            schema_version: raw["schemaVersion"].as_u64().unwrap_or(1) as u32,
            parameters: params,
        };
        let tags: Vec<String> = raw["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        list.push(MotionTemplateSummary {
            id: entry.id.to_owned(),
            name: raw["name"].as_str().unwrap_or(entry.id).to_owned(),
            engine: GraphicsEngineId::Hyperframes,
            category: raw["category"].as_str().unwrap_or("general").to_owned(),
            description: raw["description"].as_str().unwrap_or("").to_owned(),
            default_duration_ms: raw["defaultDurationMs"].as_u64().unwrap_or(3200),
            width: raw["width"].as_u64().unwrap_or(1080) as u32,
            height: raw["height"].as_u64().unwrap_or(1920) as u32,
            manifest,
            tags,
            license: raw["license"].as_str().unwrap_or("Apache-2.0").to_owned(),
        });
    }
    list
}

/// Returns all **25** curated vertical `9:16` (`1080×1920`) motion templates (`8` Native + `17` HyperFrames).
pub fn builtin_motion_templates() -> Vec<MotionTemplateSummary> {
    let mut all = builtin_native_motion_templates();
    all.extend(builtin_hyperframes_motion_templates());
    all
}

/// Normalizes aliases (`"tpl.lower_third"`, `"lower_third"`, `"native.lower_third"`,
/// `"metric_counter_card"`, and all 8 `CRE-08c` `anim.*` kinetic presets) to their canonical `MotionTemplateSummary`.
pub fn find_builtin_motion_template(query_id: &str) -> Option<MotionTemplateSummary> {
    let clean = query_id.trim();
    if clean.is_empty() {
        return None;
    }
    let anim_mapped = match clean.to_ascii_lowercase().as_str() {
        "anim.word_stagger" | "word_stagger" => Some("hf.word_stagger_reveal"),
        "anim.character_stagger" | "character_stagger" => Some("hf.character_stagger_pop"),
        "anim.blur_reveal" | "blur_reveal" | "anim.mask_reveal" | "mask_reveal" => {
            Some("hf.blur_mask_headline")
        }
        "anim.highlight_reveal"
        | "highlight_reveal"
        | "anim.animated_underline"
        | "animated_underline" => Some("hf.highlight_marker_sweep"),
        "anim.kinetic_typography" | "kinetic_typography" => Some("hf.kinetic_hook_stack"),
        "anim.number_counter" | "number_counter" => Some("hf.animated_number_ring"),
        _ => None,
    };
    let normalized = if let Some(mapped) = anim_mapped {
        mapped.to_owned()
    } else if let Some(rest) = clean.strip_prefix("tpl.") {
        format!("native.{rest}")
    } else if !clean.contains('.') {
        let native_cand = format!("native.{clean}");
        if builtin_native_motion_templates()
            .iter()
            .any(|t| t.id == native_cand)
        {
            native_cand
        } else {
            format!("hf.{clean}")
        }
    } else {
        clean.to_owned()
    };

    builtin_motion_templates()
        .into_iter()
        .find(|t| t.id.eq_ignore_ascii_case(&normalized))
}

/// Returns the raw `index.html` and directory slug for a built-in `hf.*` template.
pub fn builtin_hyperframes_template_html(
    template_id: &str,
) -> Option<(&'static str, &'static str)> {
    let clean = template_id.trim();
    let cand = if clean.starts_with("hf.") {
        clean.to_owned()
    } else {
        format!("hf.{clean}")
    };
    EMBEDDED_HF_TEMPLATES
        .iter()
        .find(|e| e.id.eq_ignore_ascii_case(&cand))
        .map(|e| (e.dir_name, e.index_html))
}

/// Resolves the on-disk `resources/hyperframes-templates/` directory if running from workspace or bundle.
pub fn locate_hyperframes_templates_root() -> Option<PathBuf> {
    let manifest_rel =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources/hyperframes-templates");
    if manifest_rel.is_dir() {
        return Some(manifest_rel);
    }
    if let Some(os_paths) = crate::settings::paths::OsPaths::resolve()
        && let Some(parent) = os_paths.creative_resources_dir.parent()
    {
        let cand = parent.join("hyperframes-templates");
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

/// Instantiates any of the 25 built-in templates (`native.*` / `tpl.*` or `hf.*`) into a validated
/// `GraphicAsset` + its package `src/` file map (`{"scene.json": ...}` or `{"index.html": ...}`),
/// optionally persisting directly into `<package_root>/graphics/<id>/src/` (`GFX-06`, `GFX-08`).
pub fn instantiate_motion_template(
    template_id: &str,
    custom_name: Option<&str>,
    duration_override_ms: Option<u64>,
    parameter_overrides: Option<&Map<String, Value>>,
    project_sources: &[Source],
    package_root: Option<&Path>,
) -> Result<(GraphicAsset, BTreeMap<String, String>), GraphicsError> {
    let tpl =
        find_builtin_motion_template(template_id).ok_or_else(|| GraphicsError::LintFailed {
            message: format!("Unknown motion template `{template_id}`."),
            diagnostics: Vec::new(),
        })?;

    let mut manifest = tpl.manifest.clone();
    if let Some(patch) = parameter_overrides {
        manifest
            .apply_parameter_patch(patch, project_sources)
            .map_err(|e| GraphicsError::LintFailed {
                message: format!("Invalid parameter override for `{}`: {e}", tpl.id),
                diagnostics: Vec::new(),
            })?;
    }

    let duration_ms = duration_override_ms
        .unwrap_or(tpl.default_duration_ms)
        .clamp(200, 60_000);
    let fps_num = 30u32;
    let fps_den = 1u32;
    let frame_count = (((duration_ms as f64 / 1000.0) * f64::from(fps_num)).round() as u32).max(1);
    let graphic_id = format!("gfx_{}", Uuid::now_v7().simple());
    let source_dir_rel = format!("graphics/{graphic_id}/src");

    let mut font_families = Vec::new();
    for p in &manifest.parameters {
        if p.param_type == GraphicParameterType::Font
            && let Some(f) = p.value.as_str()
            && !font_families.iter().any(|x| x == f)
        {
            font_families.push(f.to_owned());
        }
    }
    if font_families.is_empty() {
        font_families.push("Space Grotesk".into());
    }

    let mut files = BTreeMap::new();
    let (source_format, entry_file) = match tpl.engine {
        GraphicsEngineId::UgliNative => {
            let scene_json = build_native_template_scene_json(&tpl.id, &manifest, duration_ms)?;
            files.insert("scene.json".into(), scene_json);
            (
                GraphicSourceFormat::MotionSceneJson,
                "scene.json".to_owned(),
            )
        }
        GraphicsEngineId::Hyperframes => {
            let (_dir_slug, base_html) =
                builtin_hyperframes_template_html(&tpl.id).ok_or_else(|| {
                    GraphicsError::Internal(format!("Missing embedded HTML for `{}`", tpl.id))
                })?;
            let with_vars = manifest
                .inject_into_hyperframes_html(base_html)
                .map_err(|e| GraphicsError::Internal(e.to_string()))?;
            let injected_html = inject_duration_into_hyperframes_html(&with_vars, duration_ms);
            files.insert("index.html".into(), injected_html);
            (
                GraphicSourceFormat::HyperframesHtml,
                "index.html".to_owned(),
            )
        }
        other => {
            return Err(GraphicsError::Internal(format!(
                "Unsupported built-in template engine `{other:?}`"
            )));
        }
    };

    let kind = if tpl.id == "native.chapter_card" {
        GraphicKind::FullFrameScene
    } else {
        GraphicKind::OverlayTransparent
    };
    let asset = GraphicAsset {
        id: graphic_id,
        name: custom_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&tpl.name)
            .to_owned(),
        kind,
        engine: tpl.engine,
        engine_version: match tpl.engine {
            GraphicsEngineId::UgliNative => env!("CARGO_PKG_VERSION").into(),
            GraphicsEngineId::Hyperframes => super::HYPERFRAMES_PINNED_VERSION.into(),
            _ => "1.0.0".into(),
        },
        source_format,
        source_dir_rel,
        entry_file,
        template_id: Some(tpl.id.clone()),
        manifest,
        approved_asset_refs: Vec::new(),
        font_families,
        width: tpl.width,
        height: tpl.height,
        fps_num,
        fps_den,
        duration_ms,
        frame_count,
        alpha_mode: AlphaChannelMode::StraightAlpha,
        source_revision: 1,
        render_status: GraphicRenderState::Unrendered,
        draft_artifact: None,
        final_artifact: None,
        preview_frames_rel: Vec::new(),
        diagnostics: Vec::new(),
    };
    asset
        .validate(project_sources)
        .map_err(|e| GraphicsError::Internal(e.to_string()))?;

    if let Some(pkg) = package_root {
        asset
            .write_source_files(pkg, &files)
            .map_err(|e| GraphicsError::Io(e.to_string()))?;
    }

    Ok((asset, files))
}

/// Rebuilds `scene.json` for a Tier 0 `native.*` template whenever its `GraphicParameterManifest` changes.
pub fn build_native_template_scene_json(
    template_id: &str,
    manifest: &GraphicParameterManifest,
    duration_ms: u64,
) -> Result<String, GraphicsError> {
    let slug = template_id
        .trim_start_matches("native.")
        .trim_start_matches("tpl.");
    let anim_id = match slug {
        "lower_third" => AnimationTemplateId::LowerThird,
        "step_badge" => AnimationTemplateId::StepBadge,
        "chapter_card" => AnimationTemplateId::ChapterCard,
        "hook_title_card" => AnimationTemplateId::HookTitleCard,
        "big_stat_counter" => AnimationTemplateId::BigStatCounter,
        "vs_comparison_card" => AnimationTemplateId::VsComparisonCard,
        "prompt_command_bar" => AnimationTemplateId::PromptCommandBar,
        "social_cta_endcard" => AnimationTemplateId::SocialCtaEndcard,
        other => {
            return Err(GraphicsError::LintFailed {
                message: format!("Unknown native MotionScene template `{other}`"),
                diagnostics: Vec::new(),
            });
        }
    };

    let vars = manifest.to_runtime_variables_map();
    let get_str = |k: &str| vars.get(k).and_then(Value::as_str);
    let get_f64 = |k: &str| vars.get(k).and_then(Value::as_f64);

    let title = get_str("title").unwrap_or("Ugli Core");
    let dur_sec = (duration_ms as f64 / 1000.0).clamp(0.2, 60.0);
    let layout_ctx = AnimationLayoutContext {
        is_vertical_9x16: true,
        captions_enabled: true,
        captions_at_bottom: true,
        placement: AnimationPlacement::Auto,
    };
    let scene = build_animation_template_with_params(
        anim_id,
        title,
        dur_sec,
        layout_ctx,
        AnimationTemplateParams {
            subtitle: get_str("subtitle"),
            accent_hex: get_str("accentColor"),
            eyebrow: get_str("eyebrow"),
            stat_from: get_f64("from"),
            stat_to: get_f64("to"),
            stat_suffix: get_str("suffix"),
            caption: get_str("caption"),
            left_label: get_str("leftLabel"),
            left_text: get_str("leftText"),
            right_label: get_str("rightLabel"),
            right_text: get_str("rightText"),
            handle: get_str("handle"),
            preferred_free_y: None,
        },
    );
    serde_json::to_string_pretty(&scene).map_err(|e| GraphicsError::Internal(e.to_string()))
}

/// Cryptographic/byte-exact Workflow A verifier (`Doc 18 §1.3`): returns `true` ONLY when `files`
/// contains a single `index.html` whose entire HTML/CSS/JS outside the validated
/// `data-composition-variables` and `data-duration` attributes matches one of Ugli's compile-time
/// embedded `EMBEDDED_HF_TEMPLATES` byte-for-byte.
pub fn is_content_verified_builtin_hyperframes_files(files: &BTreeMap<String, String>) -> bool {
    for k in files.keys() {
        if k != "index.html" && k != "ugli-fonts.css" {
            return false;
        }
    }
    let Some(candidate_html) = files.get("index.html") else {
        return false;
    };
    let Ok(candidate_manifest) = GraphicParameterManifest::from_hyperframes_html(candidate_html)
    else {
        return false;
    };
    if candidate_manifest.validate(&[]).is_err() {
        return false;
    }
    let parsed_dur_ms = extract_data_duration_ms(candidate_html);

    for tpl in builtin_hyperframes_motion_templates() {
        if tpl.manifest.parameters.len() != candidate_manifest.parameters.len() {
            continue;
        }
        let schema_matches = tpl
            .manifest
            .parameters
            .iter()
            .zip(candidate_manifest.parameters.iter())
            .all(|(a, b)| a.id == b.id && a.param_type == b.param_type);
        if !schema_matches {
            continue;
        }
        let Some((_dir, base_html)) = builtin_hyperframes_template_html(&tpl.id) else {
            continue;
        };
        let Ok(reconstructed_vars) = candidate_manifest.inject_into_hyperframes_html(base_html)
        else {
            continue;
        };
        if &reconstructed_vars == candidate_html {
            return true;
        }
        if let Some(dur_ms) = parsed_dur_ms {
            let reconstructed_full =
                inject_duration_into_hyperframes_html(&reconstructed_vars, dur_ms);
            if &reconstructed_full == candidate_html {
                return true;
            }
        }
    }
    false
}

/// On-disk directory variant of `is_content_verified_builtin_hyperframes_files` for `HyperFramesCliAdapter::render`.
pub fn is_content_verified_builtin_hyperframes_dir(src_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(src_dir) else {
        return false;
    };
    let mut files = BTreeMap::new();
    for entry in rd {
        let Ok(entry) = entry else {
            return false;
        };
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_dir() {
            // Only system-staged `fonts` or `assets` directories may exist; any other subdirectory is custom code!
            if name == "fonts" || name == "assets" {
                continue;
            }
            return false;
        }
        if name == "ugli-fonts.css" {
            continue;
        }
        if name != "index.html" {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            return false;
        };
        files.insert(name, text);
    }
    is_content_verified_builtin_hyperframes_files(&files)
}

fn extract_data_duration_ms(html: &str) -> Option<u64> {
    let lower = html.to_ascii_lowercase();
    let idx = lower.find("data-duration=")?;
    let rest = html[idx + "data-duration=".len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let val_str = &rest[1..];
    let end = val_str.find(quote)?;
    let secs: f64 = val_str[..end].trim().parse().ok()?;
    if !secs.is_finite() || !(0.2..=60.0).contains(&secs) {
        return None;
    }
    Some((secs * 1000.0).round() as u64)
}

/// Synchronizes `<package_root>/<asset.source_dir_rel>/src/{scene.json | index.html}` and
/// `manifest.json` on disk after `asset.manifest` parameters are mutated (e.g., by `apply_style_pack`
/// or `update_parameters`), preserving any custom user-authored HTML compositions untouched.
pub fn sync_graphic_template_sources_on_disk(
    asset: &GraphicAsset,
    package_root: &Path,
) -> Result<bool, GraphicsError> {
    if !package_root.is_dir() {
        return Ok(false);
    }
    let Some(ref tpl_id) = asset.template_id else {
        let _ = asset.write_manifest_and_revision_backup(package_root, None);
        return Ok(false);
    };
    let Some(tpl) = find_builtin_motion_template(tpl_id) else {
        let _ = asset.write_manifest_and_revision_backup(package_root, None);
        return Ok(false);
    };

    match tpl.engine {
        GraphicsEngineId::UgliNative
            if asset.source_format == GraphicSourceFormat::MotionSceneJson =>
        {
            let scene_json =
                build_native_template_scene_json(&tpl.id, &asset.manifest, asset.duration_ms)?;
            let mut files = BTreeMap::new();
            files.insert(asset.entry_file.clone(), scene_json);
            asset
                .write_source_files(package_root, &files)
                .map_err(GraphicsError::Io)?;
            Ok(true)
        }
        GraphicsEngineId::Hyperframes
            if asset.source_format == GraphicSourceFormat::HyperframesHtml =>
        {
            let base_dir = asset
                .package_graphic_dir(package_root)
                .map_err(|e| GraphicsError::Internal(e.to_string()))?;
            let src_dir = base_dir.join("src");
            if !src_dir.exists() || is_content_verified_builtin_hyperframes_dir(&src_dir) {
                let Some((_slug, base_html)) = builtin_hyperframes_template_html(&tpl.id) else {
                    return Ok(false);
                };
                let with_vars = asset
                    .manifest
                    .inject_into_hyperframes_html(base_html)
                    .map_err(|e| GraphicsError::Internal(e.to_string()))?;
                let injected_html =
                    inject_duration_into_hyperframes_html(&with_vars, asset.duration_ms);
                let mut files = BTreeMap::new();
                files.insert(asset.entry_file.clone(), injected_html);
                asset
                    .write_source_files(package_root, &files)
                    .map_err(GraphicsError::Io)?;
                Ok(true)
            } else {
                // Custom-modified HTML composition: update only `data-composition-variables` + `manifest.json`.
                let entry_path = src_dir.join(&asset.entry_file);
                if let Ok(existing_html) = std::fs::read_to_string(&entry_path)
                    && let Ok(updated_html) =
                        asset.manifest.inject_into_hyperframes_html(&existing_html)
                {
                    let mut files = BTreeMap::new();
                    files.insert(asset.entry_file.clone(), updated_html);
                    asset
                        .write_source_files(package_root, &files)
                        .map_err(GraphicsError::Io)?;
                    return Ok(true);
                }
                let _ = asset.write_manifest_and_revision_backup(package_root, None);
                Ok(false)
            }
        }
        _ => {
            let _ = asset.write_manifest_and_revision_backup(package_root, None);
            Ok(false)
        }
    }
}
