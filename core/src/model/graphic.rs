//! Motion Graphics Asset & Editable Parameter Manifest Domain Model (`GFX-03`).
//!
//! Separates reusable, parameterized or custom motion-graphics asset definitions (`GraphicAsset`,
//! persisted on `Project.graphic_assets` and stored on disk under `.ugli/graphics/<id>/`) from
//! timeline placements (`MediaOverlay` V4 in `core/src/model/overlay.rs`), enabling `0 ms`
//! zero-regeneration moves, duplicates, trims, scales, rotations, and word-anchored ripple edits.

use super::{ModelError, source::Source};
use crate::typography::find_bundled_font;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const MAX_GRAPHIC_ASSETS: usize = 64;
pub const MAX_GRAPHIC_PARAMETERS: usize = 48;
pub const MAX_GRAPHIC_SOURCE_FILES: usize = 20;
pub const MAX_GRAPHIC_SOURCE_TOTAL_BYTES: usize = 512 * 1024;
pub const MIN_GRAPHIC_DURATION_MS: u64 = 100;
pub const MAX_GRAPHIC_DURATION_MS: u64 = 60_000;

fn default_schema_version_1() -> u32 {
    1
}

fn default_source_revision_1() -> u64 {
    1
}

fn default_canvas_w() -> u32 {
    1080
}

fn default_canvas_h() -> u32 {
    1920
}

fn default_fps_num() -> u32 {
    30
}

fn default_fps_den() -> u32 {
    1
}

fn default_entry_file() -> String {
    "index.html".into()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Graphics rendering engine identifier (`Tier 0` Native Rust, `Tier 1` Sandboxed HyperFrames,
/// and optional `Tier 2` P3 customer-installed BYO adapters).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum GraphicsEngineId {
    #[default]
    UgliNative,
    Hyperframes,
    RemotionByo,
    ManimByo,
}

impl GraphicsEngineId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UgliNative => "ugli_native",
            Self::Hyperframes => "hyperframes",
            Self::RemotionByo => "remotion_byo",
            Self::ManimByo => "manim_byo",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ugli_native" | "native" => Some(Self::UgliNative),
            "hyperframes" | "hf" => Some(Self::Hyperframes),
            "remotion_byo" | "remotion" => Some(Self::RemotionByo),
            "manim_byo" | "manim" => Some(Self::ManimByo),
            _ => None,
        }
    }
}

/// Compositional role of a `GraphicAsset` on the timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicKind {
    #[default]
    OverlayTransparent,
    FullFrameScene,
    StingerTransition,
}

/// Authoritative editable source representation stored inside `.ugli/graphics/<id>/src/`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicSourceFormat {
    MotionSceneJson,
    LottieJson,
    Svg,
    #[default]
    HyperframesHtml,
    RemotionTsx,
    ManimPy,
}

/// Straight-alpha vs opaque channel contract (`colorkey` black-background hacks are prohibited).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphaChannelMode {
    Opaque,
    #[default]
    StraightAlpha,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicDiagnosticSeverity {
    #[default]
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicDiagnostic {
    pub severity: GraphicDiagnosticSeverity,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_s: Option<f64>,
}

/// Metadata pointing to a content-addressed `blake3` rendered draft (`.webm` / `.mov`) or final (`.mov` ProRes 4444).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedGraphicRender {
    pub cache_key: String,
    pub rel_path: String,
    pub source_revision: u64,
    pub width: u32,
    pub height: u32,
}

impl CachedGraphicRender {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.cache_key.trim().is_empty()
            || !is_safe_package_rel_path(&self.rel_path)
            || self.source_revision == 0
            || !(64..=3840).contains(&self.width)
            || !(64..=3840).contains(&self.height)
        {
            return Err(ModelError::Invalid(
                "invalid cached graphic render artifact",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GraphicRenderState {
    #[default]
    Unrendered,
    Queued {
        #[serde(rename = "jobId")]
        job_id: String,
    },
    Rendering {
        #[serde(rename = "jobId")]
        job_id: String,
        #[serde(rename = "progressPct")]
        progress_pct: u8,
    },
    DraftReady,
    FinalReady,
    Failed {
        #[serde(
            rename = "keepPreviousRevision",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        keep_previous_revision: Option<u64>,
    },
}

/// All 11 validated parameter types supported by `GraphicParameterManifest` (§5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicParameterType {
    String,
    Number,
    Color,
    Boolean,
    Font,
    Enum,
    AssetRef,
    Point2d,
    Scale,
    DurationS,
    SpeedMultiplier,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicEnumOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicParameterSpec {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub param_type: GraphicParameterType,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_fonts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<GraphicEnumOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
}

impl GraphicParameterSpec {
    pub fn validate(&self, project_sources: &[Source]) -> Result<(), ModelError> {
        if !is_valid_param_identifier(&self.id) || self.label.trim().is_empty() {
            return Err(ModelError::Invalid(
                "graphic parameter id must be alphanumeric/underscore and label non-empty",
            ));
        }
        self.validate_value(&self.value, project_sources)?;
        if let Some(ref def_val) = self.default {
            self.validate_value(def_val, project_sources)?;
        }
        Ok(())
    }

    pub fn validate_value(
        &self,
        val: &Value,
        project_sources: &[Source],
    ) -> Result<(), ModelError> {
        match self.param_type {
            GraphicParameterType::String => {
                let s = val.as_str().ok_or(ModelError::Invalid(
                    "string parameter requires string value",
                ))?;
                let cap = self.max_length.unwrap_or(256).clamp(1, 2048);
                if s.chars().count() > cap {
                    return Err(ModelError::Invalid("string parameter exceeds maxLength"));
                }
            }
            GraphicParameterType::Number => {
                let n = val
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid(
                        "number parameter requires finite number",
                    ))?;
                let min_v = self.min.unwrap_or(-1_000_000_000.0);
                let max_v = self.max.unwrap_or(1_000_000_000.0);
                if min_v > max_v || n < min_v - 1e-9 || n > max_v + 1e-9 {
                    return Err(ModelError::Invalid(
                        "number parameter out of min..max bounds",
                    ));
                }
                if let Some(st) = self.step
                    && (!st.is_finite() || st <= 0.0)
                {
                    return Err(ModelError::Invalid("number parameter step must be > 0"));
                }
            }
            GraphicParameterType::Color => {
                let s = val
                    .as_str()
                    .ok_or(ModelError::Invalid("color parameter requires hex string"))?;
                if !is_valid_hex_color(s) {
                    return Err(ModelError::Invalid(
                        "color parameter must be #RRGGBB or #RRGGBBAA",
                    ));
                }
            }
            GraphicParameterType::Boolean => {
                if !val.is_boolean() {
                    return Err(ModelError::Invalid(
                        "boolean parameter requires true or false",
                    ));
                }
            }
            GraphicParameterType::Font => {
                let s = val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or(ModelError::Invalid(
                        "font parameter requires font family/id",
                    ))?;
                let resolved = find_bundled_font(s).ok_or(ModelError::Invalid(
                    "unknown font not in offline OFL-1.1 pack",
                ))?;
                if !self.allowed_fonts.is_empty()
                    && !self.allowed_fonts.iter().any(|allowed| {
                        allowed.eq_ignore_ascii_case(s)
                            || allowed.eq_ignore_ascii_case(&resolved.id)
                            || allowed.eq_ignore_ascii_case(&resolved.family)
                    })
                {
                    return Err(ModelError::Invalid(
                        "font parameter not in manifest allowedFonts",
                    ));
                }
            }
            GraphicParameterType::Enum => {
                if self.options.is_empty() {
                    return Err(ModelError::Invalid(
                        "enum parameter requires non-empty options",
                    ));
                }
                let s = val
                    .as_str()
                    .ok_or(ModelError::Invalid("enum parameter requires string value"))?;
                if !self.options.iter().any(|opt| opt.value == s) {
                    return Err(ModelError::Invalid(
                        "enum parameter value not in declared options",
                    ));
                }
            }
            GraphicParameterType::AssetRef => {
                if val.is_null() {
                    if self.optional {
                        return Ok(());
                    }
                    return Err(ModelError::Invalid(
                        "non-optional asset_ref parameter cannot be null",
                    ));
                }
                let s = val
                    .as_str()
                    .map(str::trim)
                    .ok_or(ModelError::Invalid("asset_ref requires string or null"))?;
                if s.is_empty() {
                    if self.optional {
                        return Ok(());
                    }
                    return Err(ModelError::Invalid(
                        "non-optional asset_ref parameter cannot be empty",
                    ));
                }
                if !is_safe_package_rel_path(s) {
                    return Err(ModelError::Invalid(
                        "asset_ref must be a project SourceId or relative staged asset ref, never an absolute path, traversal, or URI",
                    ));
                }
                if !project_sources.is_empty()
                    && !s.starts_with("assets/")
                    && !project_sources
                        .iter()
                        .any(|src| src.id.as_uuid().to_string() == s)
                {
                    return Err(ModelError::Invalid(
                        "asset_ref SourceId does not match any source in project",
                    ));
                }
            }
            GraphicParameterType::Point2d => {
                let obj = val.as_object().ok_or(ModelError::Invalid(
                    "point2d parameter requires {x, y} object",
                ))?;
                let x = obj
                    .get("x")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid("point2d.x must be finite number"))?;
                let y = obj
                    .get("y")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid("point2d.y must be finite number"))?;
                if !(-2.0..=2.0).contains(&x) || !(-2.0..=2.0).contains(&y) {
                    return Err(ModelError::Invalid(
                        "point2d coordinates must be within -2.0..=2.0",
                    ));
                }
            }
            GraphicParameterType::Scale => {
                let s = val
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid(
                        "scale parameter requires finite number",
                    ))?;
                let lo = self.min.unwrap_or(0.05).max(0.05);
                let hi = self.max.unwrap_or(4.0).min(4.0);
                if !(lo..=hi).contains(&s) {
                    return Err(ModelError::Invalid(
                        "scale parameter must be within 0.05..=4.0",
                    ));
                }
            }
            GraphicParameterType::DurationS => {
                let d = val
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid(
                        "duration_s parameter requires finite seconds",
                    ))?;
                let lo = self.min.unwrap_or(0.3).max(0.1);
                let hi = self.max.unwrap_or(60.0).min(60.0);
                if !(lo..=hi).contains(&d) {
                    return Err(ModelError::Invalid(
                        "duration_s parameter must be within 0.3..=60.0",
                    ));
                }
            }
            GraphicParameterType::SpeedMultiplier => {
                let sp = val
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or(ModelError::Invalid(
                        "speed_multiplier requires finite number",
                    ))?;
                let lo = self.min.unwrap_or(0.25).max(0.25);
                let hi = self.max.unwrap_or(3.0).min(3.0);
                if !(lo..=hi).contains(&sp) {
                    return Err(ModelError::Invalid(
                        "speed_multiplier parameter must be within 0.25..=3.0",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Typed parameter manifest shared across MCP agents, HyperFrames `data-composition-variables`,
/// and the React 19 Right Motion Inspector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicParameterManifest {
    #[serde(default = "default_schema_version_1")]
    pub schema_version: u32,
    #[serde(default)]
    pub parameters: Vec<GraphicParameterSpec>,
}

impl Default for GraphicParameterManifest {
    fn default() -> Self {
        Self {
            schema_version: 1,
            parameters: Vec::new(),
        }
    }
}

impl GraphicParameterManifest {
    pub fn validate(&self, project_sources: &[Source]) -> Result<(), ModelError> {
        if self.schema_version != 1 {
            return Err(ModelError::Invalid(
                "unsupported GraphicParameterManifest schemaVersion",
            ));
        }
        if self.parameters.len() > MAX_GRAPHIC_PARAMETERS {
            return Err(ModelError::Invalid(
                "too many parameters in GraphicParameterManifest",
            ));
        }
        let mut seen = BTreeSet::new();
        for p in &self.parameters {
            p.validate(project_sources)?;
            if !seen.insert(&p.id) {
                return Err(ModelError::Invalid(
                    "duplicate parameter id in GraphicParameterManifest",
                ));
            }
        }
        Ok(())
    }

    /// Applies a key-value parameter patch strictly (`--strict-variables` parity: rejects unknown keys
    /// and out-of-bounds values before mutating). Returns `Ok(true)` if any value actually changed.
    pub fn apply_parameter_patch(
        &mut self,
        patch: &Map<String, Value>,
        project_sources: &[Source],
    ) -> Result<bool, ModelError> {
        let mut next = self.clone();
        let mut changed = false;
        for (key, val) in patch {
            let Some(spec) = next.parameters.iter_mut().find(|p| &p.id == key) else {
                return Err(ModelError::Invalid(
                    "unknown graphic parameter key (not declared in manifest)",
                ));
            };
            spec.validate_value(val, project_sources)?;
            let normalized_val = if spec.param_type == GraphicParameterType::Font
                && let Some(raw_font) = val.as_str()
                && let Some(resolved) = find_bundled_font(raw_font)
            {
                Value::String(resolved.family.to_owned())
            } else {
                val.clone()
            };
            if spec.value != normalized_val {
                spec.value = normalized_val;
                changed = true;
            }
        }
        next.validate(project_sources)?;
        *self = next;
        Ok(changed)
    }

    /// Produces a deterministic sorted `id -> value` JSON map for HyperFrames `--variables-file`
    /// and `blake3` cache hashing.
    pub fn to_runtime_variables_map(&self) -> Map<String, Value> {
        let mut sorted: Vec<&GraphicParameterSpec> = self.parameters.iter().collect();
        sorted.sort_by(|a, b| a.id.cmp(&b.id));
        let mut out = Map::new();
        for p in sorted {
            out.insert(p.id.clone(), p.value.clone());
        }
        out
    }

    /// Serializes `self.parameters` as compact JSON suitable for `data-composition-variables='[...]'`.
    pub fn to_composition_variables_json(&self) -> Result<String, ModelError> {
        serde_json::to_string(&self.parameters)
            .map_err(|_| ModelError::Invalid("failed serializing data-composition-variables"))
    }

    /// Parses `data-composition-variables` from a HyperFrames `index.html` document.
    /// Supports both array-of-specs `[ { "id": ..., "type": ... } ]` and shorthand key-value object maps.
    pub fn from_hyperframes_html(html: &str) -> Result<Self, ModelError> {
        let Some(raw_attr) = extract_html_attribute(html, "data-composition-variables") else {
            return Ok(Self::default());
        };
        let unescaped = unescape_html_entities(&raw_attr);
        let parsed: Value = serde_json::from_str(&unescaped)
            .map_err(|_| ModelError::Invalid("malformed JSON in data-composition-variables"))?;
        Self::from_composition_variables_value(&parsed)
    }

    pub fn from_composition_variables_value(parsed: &Value) -> Result<Self, ModelError> {
        match parsed {
            Value::Array(items) => {
                let mut params = Vec::with_capacity(items.len());
                for item in items {
                    let spec: GraphicParameterSpec =
                        serde_json::from_value(item.clone()).map_err(|_| {
                            ModelError::Invalid(
                                "invalid GraphicParameterSpec in data-composition-variables array",
                            )
                        })?;
                    params.push(spec);
                }
                let manifest = Self {
                    schema_version: 1,
                    parameters: params,
                };
                manifest.validate(&[])?;
                Ok(manifest)
            }
            Value::Object(map) => {
                let mut params = Vec::with_capacity(map.len());
                for (k, v) in map {
                    let param_type = match v {
                        Value::Bool(_) => GraphicParameterType::Boolean,
                        Value::Number(_) => GraphicParameterType::Number,
                        Value::String(s) if is_valid_hex_color(s) => GraphicParameterType::Color,
                        Value::String(_) => GraphicParameterType::String,
                        Value::Object(o) if o.contains_key("x") && o.contains_key("y") => {
                            GraphicParameterType::Point2d
                        }
                        _ => {
                            return Err(ModelError::Invalid(
                                "unsupported shorthand value in data-composition-variables",
                            ));
                        }
                    };
                    params.push(GraphicParameterSpec {
                        id: k.clone(),
                        label: humanize_identifier(k),
                        param_type,
                        value: v.clone(),
                        default: Some(v.clone()),
                        group: None,
                        max_length: None,
                        min: None,
                        max: None,
                        step: None,
                        unit: None,
                        allowed_fonts: Vec::new(),
                        options: Vec::new(),
                        accept_kinds: Vec::new(),
                        optional: false,
                    });
                }
                let manifest = Self {
                    schema_version: 1,
                    parameters: params,
                };
                manifest.validate(&[])?;
                Ok(manifest)
            }
            _ => Err(ModelError::Invalid(
                "data-composition-variables must be a JSON array or object",
            )),
        }
    }

    /// Injects or updates `data-composition-variables='[...]'` on `<html ...>` or `<body ...>`.
    pub fn inject_into_hyperframes_html(&self, html: &str) -> Result<String, ModelError> {
        let json_str = escape_html_single_quoted_attr(&self.to_composition_variables_json()?);
        let attr_markup = format!("data-composition-variables='{json_str}'");
        if let Some((start, end)) = find_html_attribute_span(html, "data-composition-variables") {
            let mut updated = String::with_capacity(html.len() + attr_markup.len());
            updated.push_str(&html[..start]);
            updated.push_str(&attr_markup);
            updated.push_str(&html[end..]);
            return Ok(updated);
        }
        for tag in ["<body", "<html"] {
            if let Some(pos) = html.to_ascii_lowercase().find(tag) {
                let insert_at = pos + tag.len();
                let mut updated = String::with_capacity(html.len() + attr_markup.len() + 2);
                updated.push_str(&html[..insert_at]);
                updated.push(' ');
                updated.push_str(&attr_markup);
                updated.push_str(&html[insert_at..]);
                return Ok(updated);
            }
        }
        Ok(html.to_owned())
    }
}

/// Injects or updates `data-duration="<seconds>"` on `<body ...>` or `<html ...>` so HyperFrames
/// templates and `window.__timelines[0].duration()` stay synchronized with `duration_override_ms`.
pub fn inject_duration_into_hyperframes_html(html: &str, duration_ms: u64) -> String {
    let dur_sec = (duration_ms as f64 / 1000.0).clamp(0.2, 60.0);
    let formatted = format!("{dur_sec:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned();
    let attr_markup = format!("data-duration=\"{formatted}\"");
    if let Some((start, end)) = find_html_attribute_span(html, "data-duration") {
        let mut updated = String::with_capacity(html.len() + attr_markup.len());
        updated.push_str(&html[..start]);
        updated.push_str(&attr_markup);
        updated.push_str(&html[end..]);
        return updated;
    }
    for tag in ["<body", "<html"] {
        if let Some(pos) = html.to_ascii_lowercase().find(tag) {
            let insert_at = pos + tag.len();
            let mut updated = String::with_capacity(html.len() + attr_markup.len() + 2);
            updated.push_str(&html[..insert_at]);
            updated.push(' ');
            updated.push_str(&attr_markup);
            updated.push_str(&html[insert_at..]);
            return updated;
        }
    }
    html.to_owned()
}

/// Reusable parameterized or custom motion-graphics asset persisted on `Project.graphic_assets`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicAsset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: GraphicKind,
    #[serde(default)]
    pub engine: GraphicsEngineId,
    #[serde(default)]
    pub engine_version: String,
    #[serde(default)]
    pub source_format: GraphicSourceFormat,
    pub source_dir_rel: String,
    #[serde(default = "default_entry_file")]
    pub entry_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(default)]
    pub manifest: GraphicParameterManifest,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_asset_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub font_families: Vec<String>,
    #[serde(default = "default_canvas_w")]
    pub width: u32,
    #[serde(default = "default_canvas_h")]
    pub height: u32,
    #[serde(default = "default_fps_num")]
    pub fps_num: u32,
    #[serde(default = "default_fps_den")]
    pub fps_den: u32,
    pub duration_ms: u64,
    #[serde(default)]
    pub frame_count: u32,
    #[serde(default)]
    pub alpha_mode: AlphaChannelMode,
    #[serde(default = "default_source_revision_1")]
    pub source_revision: u64,
    #[serde(default)]
    pub render_status: GraphicRenderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_artifact: Option<CachedGraphicRender>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_artifact: Option<CachedGraphicRender>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preview_frames_rel: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<GraphicDiagnostic>,
}

impl GraphicAsset {
    pub fn computed_frame_count(&self) -> u32 {
        if self.fps_num == 0 || self.fps_den == 0 {
            return 1;
        }
        let fps = f64::from(self.fps_num) / f64::from(self.fps_den);
        (((self.duration_ms as f64 / 1000.0) * fps).round() as u32).max(1)
    }

    pub fn validate(&self, project_sources: &[Source]) -> Result<(), ModelError> {
        if !is_safe_graphic_id(&self.id) || self.name.trim().is_empty() {
            return Err(ModelError::Invalid(
                "graphic asset id must be safe identifier and name non-empty",
            ));
        }
        if !is_safe_package_rel_path(&self.source_dir_rel)
            || !self.source_dir_rel.starts_with("graphics/")
        {
            return Err(ModelError::Invalid(
                "graphic sourceDirRel must live under graphics/<id>/",
            ));
        }
        if !is_safe_single_filename(&self.entry_file) {
            return Err(ModelError::Invalid(
                "graphic entryFile must be a single relative filename",
            ));
        }
        if !(64..=3840).contains(&self.width) || !(64..=3840).contains(&self.height) {
            return Err(ModelError::Invalid(
                "graphic width/height must be within 64..=3840",
            ));
        }
        if self.fps_num == 0 || self.fps_den == 0 {
            return Err(ModelError::Invalid(
                "graphic fps_num and fps_den must be > 0",
            ));
        }
        let fps = f64::from(self.fps_num) / f64::from(self.fps_den);
        if !fps.is_finite() || !(1.0..=240.0).contains(&fps) {
            return Err(ModelError::Invalid("graphic fps must be within 1..=240"));
        }
        if !(MIN_GRAPHIC_DURATION_MS..=MAX_GRAPHIC_DURATION_MS).contains(&self.duration_ms) {
            return Err(ModelError::Invalid(
                "graphic durationMs must be within 100..=60000",
            ));
        }
        if self.source_revision == 0 {
            return Err(ModelError::Invalid("graphic sourceRevision must be >= 1"));
        }
        if matches!(
            self.kind,
            GraphicKind::OverlayTransparent | GraphicKind::StingerTransition
        ) && self.alpha_mode != AlphaChannelMode::StraightAlpha
        {
            return Err(ModelError::Invalid(
                "overlay_transparent and stinger_transition graphics must use straight_alpha",
            ));
        }
        self.manifest.validate(project_sources)?;
        for r in &self.approved_asset_refs {
            if !is_safe_package_rel_path(r) {
                return Err(ModelError::Invalid("invalid approvedAssetRefs entry"));
            }
            if !project_sources.is_empty()
                && !r.starts_with("assets/")
                && !project_sources
                    .iter()
                    .any(|src| src.id.as_uuid().to_string() == *r)
            {
                return Err(ModelError::Invalid(
                    "approvedAssetRefs SourceId does not match any source in project",
                ));
            }
        }
        for f in &self.font_families {
            if find_bundled_font(f).is_none() {
                return Err(ModelError::Invalid(
                    "graphic fontFamilies entry not in offline OFL-1.1 pack",
                ));
            }
        }
        if let Some(ref draft) = self.draft_artifact {
            draft.validate()?;
        }
        if let Some(ref fin) = self.final_artifact {
            fin.validate()?;
        }
        for still in &self.preview_frames_rel {
            if !is_safe_package_rel_path(still) {
                return Err(ModelError::Invalid("invalid previewFramesRel path"));
            }
        }
        Ok(())
    }

    /// Returns the package directory `.ugli/graphics/<id>/` for this `GraphicAsset`.
    pub fn package_graphic_dir(&self, package_root: &Path) -> Result<PathBuf, ModelError> {
        if !is_safe_graphic_id(&self.id) {
            return Err(ModelError::Invalid("unsafe graphic id"));
        }
        Ok(package_root.join("graphics").join(&self.id))
    }

    /// Creates `.ugli/graphics/<id>/{src,revisions,renders}/` cleanly inside `package_root`,
    /// rejecting symlinks along any existing directory prefix.
    pub fn ensure_package_dirs(&self, package_root: &Path) -> Result<PathBuf, String> {
        let base = self
            .package_graphic_dir(package_root)
            .map_err(|e| e.to_string())?;
        reject_symlinks_from_root(package_root, &base)?;
        for sub in ["src", "src/assets", "revisions", "renders"] {
            let dir_path = base.join(sub);
            reject_symlinks_from_root(package_root, &dir_path)?;
            fs::create_dir_all(&dir_path)
                .map_err(|e| format!("Failed creating `{}/{sub}`: {e}", base.display()))?;
            reject_symlinks_from_root(package_root, &dir_path)?;
        }
        Ok(base)
    }

    /// Writes validated UTF-8 composition files into `.ugli/graphics/<id>/src/`, enforcing
    /// extension allowlist, file-count cap (`20`), byte-size cap (`512 KB`), symlink defense, and zero path traversal.
    pub fn write_source_files(
        &self,
        package_root: &Path,
        files: &BTreeMap<String, String>,
    ) -> Result<PathBuf, String> {
        if files.is_empty() || files.len() > MAX_GRAPHIC_SOURCE_FILES {
            return Err(format!(
                "Graphic source file count ({}) must be in 1..={MAX_GRAPHIC_SOURCE_FILES}.",
                files.len()
            ));
        }
        let total_bytes: usize = files.values().map(String::len).sum();
        if total_bytes > MAX_GRAPHIC_SOURCE_TOTAL_BYTES {
            return Err(format!(
                "Graphic source files exceed 512 KB cap ({total_bytes} bytes)."
            ));
        }
        for rel in files.keys() {
            validate_graphic_source_rel_path(rel)?;
        }
        let base = self.ensure_package_dirs(package_root)?;
        let src_dir = base.join("src");
        for (rel, content) in files {
            let target = src_dir.join(rel);
            reject_symlinks_from_root(package_root, &target)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating `{}`: {e}", parent.display()))?;
                reject_symlinks_from_root(package_root, parent)?;
            }
            reject_symlinks_from_root(package_root, &target)?;
            fs::write(&target, content.as_bytes())
                .map_err(|e| format!("Failed writing `{}`: {e}", target.display()))?;
        }
        self.write_manifest_and_revision_backup(package_root, Some(files))?;
        Ok(src_dir)
    }

    /// Persists `manifest.json` and `revisions/rev_XXXX.json` inside `.ugli/graphics/<id>/`.
    pub fn write_manifest_and_revision_backup(
        &self,
        package_root: &Path,
        files_opt: Option<&BTreeMap<String, String>>,
    ) -> Result<(), String> {
        let base = self.ensure_package_dirs(package_root)?;
        let manifest_path = base.join("manifest.json");
        reject_symlinks_from_root(package_root, &manifest_path)?;
        let manifest_doc = json!({
            "id": self.id,
            "name": self.name,
            "engine": self.engine,
            "engineVersion": self.engine_version,
            "kind": self.kind,
            "sourceFormat": self.source_format,
            "templateId": self.template_id,
            "width": self.width,
            "height": self.height,
            "fpsNum": self.fps_num,
            "fpsDen": self.fps_den,
            "durationMs": self.duration_ms,
            "sourceRevision": self.source_revision,
            "manifest": self.manifest,
        });
        let manifest_bytes = serde_json::to_vec_pretty(&manifest_doc).map_err(|e| e.to_string())?;
        fs::write(&manifest_path, manifest_bytes)
            .map_err(|e| format!("Failed writing graphic manifest.json: {e}"))?;

        let rev_doc = json!({
            "sourceRevision": self.source_revision,
            "parameters": self.manifest.to_runtime_variables_map(),
            "files": files_opt,
        });
        let rev_path = base
            .join("revisions")
            .join(format!("rev_{:04}.json", self.source_revision));
        reject_symlinks_from_root(package_root, &rev_path)?;
        let rev_bytes = serde_json::to_vec_pretty(&rev_doc).map_err(|e| e.to_string())?;
        fs::write(&rev_path, rev_bytes)
            .map_err(|e| format!("Failed writing graphic revision snapshot: {e}"))?;
        Ok(())
    }
}

fn reject_symlinks_from_root(root: &Path, target: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing to traverse symlink package root `{}`.",
            root.display()
        ));
    }
    if let Ok(rel) = target.strip_prefix(root) {
        let mut cur = root.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            if let Ok(meta) = fs::symlink_metadata(&cur)
                && meta.file_type().is_symlink()
            {
                return Err(format!(
                    "Refusing to traverse or overwrite symlink `{}` inside .ugli/graphics package.",
                    cur.display()
                ));
            }
        }
    } else if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing to traverse or overwrite symlink `{}`.",
            target.display()
        ));
    }
    Ok(())
}

fn escape_html_single_quoted_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
}

pub fn validate_graphic_source_rel_path(rel: &str) -> Result<(), String> {
    if !is_safe_package_rel_path(rel) {
        return Err(format!(
            "Unsafe relative graphic source path `{rel}` (no `..`, leading `/`, `\\`, or `:` allowed)."
        ));
    }
    let allowed_exts = ["html", "css", "js", "mjs", "svg", "json", "tsx", "ts", "py"];
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !allowed_exts.contains(&ext.as_str()) {
        return Err(format!(
            "Disallowed graphic source file extension `.{ext}` in `{rel}` (binary assets must enter via `approvedAssetIds`)."
        ));
    }
    Ok(())
}

pub fn is_safe_graphic_id(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 96
        && t == s
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        && !t.contains("..")
}

pub fn is_safe_single_filename(s: &str) -> bool {
    !s.trim().is_empty()
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains("..")
        && !s.contains(':')
        && !s.chars().any(char::is_control)
}

pub fn is_safe_package_rel_path(s: &str) -> bool {
    !s.trim().is_empty()
        && !s.starts_with('/')
        && !s.contains('\\')
        && !s.contains(':')
        && !s.chars().any(char::is_control)
        && s.split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn is_valid_param_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && s.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn is_valid_hex_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn humanize_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, ch) in raw.chars().enumerate() {
        if idx == 0 {
            out.extend(ch.to_uppercase());
        } else if ch == '_' {
            out.push(' ');
        } else if ch.is_ascii_uppercase() {
            out.push(' ');
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

fn find_html_attribute_span(html: &str, attr_name: &str) -> Option<(usize, usize)> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let start = lower.find(&needle)?;
    let val_start = start + needle.len();
    let rest = html.get(val_start..)?.trim_start();
    let ws = html.len() - val_start - rest.len();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let after_open = val_start + ws + 1;
    let close_rel = html.get(after_open..)?.find(quote)?;
    Some((start, after_open + close_rel + 1))
}

fn extract_html_attribute(html: &str, attr_name: &str) -> Option<String> {
    let (start, end) = find_html_attribute_span(html, attr_name)?;
    let slice = &html[start..end];
    let eq = slice.find('=')?;
    let val = slice[eq + 1..].trim();
    if val.len() >= 2 {
        Some(val[1..val.len() - 1].to_owned())
    } else {
        None
    }
}

fn unescape_html_entities(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}
