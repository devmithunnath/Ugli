//! Footage-aware Reel recipe catalog, retirement guard, and atomic compiler (T1–T8).
//!
//! The picker discovers eight portrait styles. Explicit IDs from older projects still resolve.
//!
//! Seasonal beta (disabled by default; hidden from discovery & execution unless enabled):
//! - `month_in_moments` ("My month in moments")
//!
//! All eight legacy whole-video preset IDs are retired and reserved so no future recipe
//! can acquire them. Saved projects created with retired presets continue to decode, edit,
//! play, and export directly from their stored timeline layers without consulting any
//! retired builder.
use super::{
    ModelError, SourceId,
    animation::ClipScope,
    audio_mix::{AudioTrackClip, VoicePolishSettings},
    color::{ColorGrade, ColorGradeScope, find_filter_preset},
    overlay::{MediaOverlay, OverlayKind},
    project::{Project, ProjectCanvas},
    recipe_planner::{
        PlanLookupError, PlanRequestOptions, flicks_to_sec, plan_reel_recipe, sec_to_flicks,
        validate_plan_for_document,
    },
    sequence::SequenceInstance,
    source::FramingMode,
    timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
    transition::{ClipTransition, TransitionKind},
    zoom::{ZoomEasing, ZoomSection},
};
use crate::{
    audio::library::{AudioClipKind, builtin_audio_library, ensure_library_wav},
    captions::{
        self,
        appearance::{Appearance, Position},
    },
    project::Document,
    time::FLICKS_PER_SECOND,
    tools::{ToolContext, versions},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use uuid::Uuid;

/// Exact set of eight retired whole-video preset IDs (reserved permanently; T1).
pub const RETIRED_VIDEO_TEMPLATE_IDS: [&str; 8] = [
    "orion_viral_hook",
    "kinetic_creator_reel",
    "clean_talking_head_shorts",
    "product_drop_reel",
    "youtube_studio_pro",
    "saas_launch_demo",
    "cinematic_storyteller",
    "podcast_highlight",
];

pub const CURATED_PORTRAIT_9X16_TEMPLATE_IDS: [&str; 13] = [
    // Hooks (Reel 13 + Reels 2/3)
    "bw_to_color_snap",
    "gesture_word_pop",
    "swipe_down_hook",
    "prop_callout_hook",
    "hand_wipe_reveal",
    // Body (Reels 2, 3, 4, 11, 12)
    "beat_sync_strobe",
    "editorial_red_white",
    "bento_vibe_grid",
    "match_cut_teleport",
    // Closing (Reels 1, 2, 4)
    "tripod_pose_drop",
    "stat_reveal_card",
    // Looks (Reels 6, 7)
    "dark_gym_cinema",
    "teal_orange_letterbox",
];

/// Native portrait clip styles introduced in v0.16.0.
pub const LAUNCH_VIDEO_TEMPLATE_IDS: [&str; 8] = [
    "layercut",
    "billboard",
    "spiral",
    "eclipse",
    "wine",
    "aurora",
    "explainer",
    "retro",
];

/// Older copied legacy recipes kept deprioritized at the bottom of the catalog.
pub const LEGACY_VIDEO_TEMPLATE_IDS: [&str; 3] =
    ["show_result_first", "one_line_one_moment", "before_after"];

pub const BETA_VIDEO_TEMPLATE_ID: &str = "month_in_moments";

/// Returns whether seasonal beta recipes (`month_in_moments`) are enabled in this runtime.
pub fn is_beta_enabled() -> bool {
    matches!(
        std::env::var("UGLI_ENABLE_REEL_BETA")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn normalize_template_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn is_retired_video_template_id(raw: &str) -> bool {
    let norm = normalize_template_id(raw);
    RETIRED_VIDEO_TEMPLATE_IDS.iter().any(|&id| id == norm)
}

pub fn retired_template_message(normalized_id: &str) -> String {
    format!(
        "Video template `{normalized_id}` has been retired and replaced by Ugli's footage-aware Reel recipes. Call `list_video_templates` to discover current styles. Existing saved projects keep opening and exporting normally; no changes were made."
    )
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum TemplateLookup {
    Active(VideoTemplate),
    Retired { normalized_id: String },
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum TemplateCategory {
    ViralReel9x16,
    Landscape16x9,
}

impl TemplateCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::ViralReel9x16 => "Reels 9:16",
            Self::Landscape16x9 => "Landscape 16:9",
        }
    }
}

/// Composable timeline role for a template block.
/// Sequential blocks (`Hook`, `Body`, `Closing`, `FullReel`) occupy ordered timeline spans;
/// parallel treatments (`Look`, `Audio`) attach across the timeline without replacing cuts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum TemplateSlotKind {
    Hook,
    Body,
    Closing,
    Look,
    Audio,
    #[default]
    FullReel,
}

impl TemplateSlotKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Body => "body",
            Self::Closing => "closing",
            Self::Look => "look",
            Self::Audio => "audio",
            Self::FullReel => "full_reel",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hook => "Hook",
            Self::Body => "Body",
            Self::Closing => "Closing",
            Self::Look => "Look",
            Self::Audio => "Audio",
            Self::FullReel => "Full Reel",
        }
    }

    pub fn is_parallel_layer(self) -> bool {
        matches!(self, Self::Look | Self::Audio)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hook" => Some(Self::Hook),
            "body" => Some(Self::Body),
            "closing" | "outro" => Some(Self::Closing),
            "look" | "grade" => Some(Self::Look),
            "audio" | "sfx" => Some(Self::Audio),
            "full_reel" | "full" => Some(Self::FullReel),
            _ => None,
        }
    }
}

/// Strict aspect-ratio availability scope for templates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum AspectRatioScope {
    #[default]
    Portrait9x16Only,
    Landscape16x9Only,
    Any,
}

impl AspectRatioScope {
    pub fn matches_project(self, project: &Project) -> bool {
        match self {
            Self::Portrait9x16Only => project.is_portrait_9x16(),
            Self::Landscape16x9Only => !project.is_portrait_9x16(),
            Self::Any => true,
        }
    }
}

/// Placement policy when applying a template block onto an existing timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplatePlacement {
    #[default]
    Auto,
    ReplaceTimeline,
    Start,
    Append,
    Range,
}

impl TemplatePlacement {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "replace" | "replace_timeline" => Some(Self::ReplaceTimeline),
            "start" | "insert_at_start" | "prepend" => Some(Self::Start),
            "append" | "append_to_end" | "end" => Some(Self::Append),
            "range" | "apply_to_range" => Some(Self::Range),
            _ => None,
        }
    }
}

/// Declarative text cue inside a data-driven `DeclarativeTemplateRecipe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeTextCue {
    pub text: String,
    /// Relative start offset within the block (0.0..=1.0).
    pub start_fraction: f64,
    /// Relative end offset within the block (0.0..=1.0).
    pub end_fraction: f64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub style: TimedTextStyle,
}

/// Declarative SFX cue placed relative to the block start or cut seams.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeSfxCue {
    pub library_id: String,
    /// Relative offset within the block (`0.0..=1.0`), or placed at every internal cut seam when `on_every_cut` is true.
    #[serde(default)]
    pub offset_fraction: f64,
    #[serde(default)]
    pub on_every_cut: bool,
    #[serde(default = "default_sfx_gain")]
    pub gain_db: f64,
}

fn default_sfx_gain() -> f64 {
    -7.0
}

/// Optional fine-grained color adjustments (e.g. Reel 7 Dark Gym Cinema: Contrast +17, Clarity +11, Temp +9, Sharp +37).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeColorAdjustments {
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default = "default_color_intensity")]
    pub intensity: f64,
    #[serde(default)]
    pub brightness: f64,
    #[serde(default)]
    pub contrast: f64,
    #[serde(default)]
    pub saturation: f64,
    #[serde(default)]
    pub temperature: f64,
    #[serde(default)]
    pub clarity: f64,
    #[serde(default)]
    pub sharpness: f64,
}

fn default_color_intensity() -> f64 {
    0.85
}

/// Data-driven declarative blueprint shared by curated built-in 9:16 templates AND user/agent-saved custom templates.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeTemplateRecipe {
    /// Target duration for this block in milliseconds.
    #[serde(default = "default_block_ms")]
    pub target_duration_ms: u32,
    /// Optional rapid beat slice duration in ms (e.g. 100ms for Reel 2/3 strobe, 400ms for Reel 4/12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_slice_ms: Option<u32>,
    /// Maximum number of slices to emit for rapid beat/montage blocks.
    #[serde(default)]
    pub max_slices: u8,
    /// Insert DipToBlack strobe transitions on alternating beat slices (Reel 2/3).
    #[serde(default)]
    pub blackout_strobe: bool,
    /// Optional clip-to-clip transition applied at internal seams or block entrance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_kind: Option<TransitionKind>,
    #[serde(default = "default_transition_ms")]
    pub transition_ms: u32,
    /// Optional B&W opener duration in ms before snapping to color (Reel 13 #5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bw_opener_ms: Option<u32>,
    /// Optional color grade adjustments applied by this block/look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<DeclarativeColorAdjustments>,
    /// Optional zoom-in scale (e.g. 1.18 for Lean-In hook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom_scale: Option<f64>,
    /// Frame footage with 16:9 cinema letterbox inside 9:16 (Reel 6).
    #[serde(default)]
    pub letterbox_16x9: bool,
    /// Build a multi-panel rounded Bento collage via `MediaOverlay` (Reel 11: 5 panels).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bento_grid_panels: Option<u8>,
    /// Text cues layered across this block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_cues: Vec<DeclarativeTextCue>,
    /// SFX cues layered on transitions/beats/text hits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sfx_cues: Vec<DeclarativeSfxCue>,
    /// Optional background music library track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_library_id: Option<String>,
    #[serde(default = "default_music_gain")]
    pub music_gain_db: f64,
    #[serde(default = "default_music_duck")]
    pub music_ducking_db: f64,
    /// Enable stylized captions when transcript words exist.
    #[serde(default)]
    pub enable_captions: bool,
}

fn default_block_ms() -> u32 {
    3500
}
fn default_transition_ms() -> u32 {
    240
}
fn default_music_gain() -> f64 {
    -18.0
}
fn default_music_duck() -> f64 {
    -10.0
}

pub fn is_template_allowed_for_project(template: &VideoTemplate, project: &Project) -> bool {
    template.aspect_scope.matches_project(project)
}

pub fn canvas_mismatch_message(template: &VideoTemplate, project: &Project) -> String {
    let current = project.effective_aspect_label();
    match template.aspect_scope {
        AspectRatioScope::Portrait9x16Only => format!(
            "Template `{}` ({}) is only available for 9:16 portrait projects (current project is {current}). Switch the project canvas to `Vertical9x16` using `set_project_canvas` first.",
            template.id, template.name
        ),
        AspectRatioScope::Landscape16x9Only => format!(
            "Template `{}` ({}) is only available for 16:9 landscape projects (current project is {current}). Switch the project canvas to `Landscape16x9` using `set_project_canvas` first.",
            template.id, template.name
        ),
        AspectRatioScope::Any => String::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecipeSlotSpec {
    pub role: String,
    pub title: String,
    pub min_count: u8,
    pub max_count: u8,
    pub min_duration_ms: u32,
    pub max_duration_ms: u32,
    pub text_policy: String,
    pub audio_policy: String,
    pub fallback: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoTemplate {
    pub id: String,
    pub name: String,
    pub recipe_version: String,
    pub tagline: String,
    pub description: String,
    pub category: TemplateCategory,
    #[serde(default)]
    pub slot_kind: TemplateSlotKind,
    #[serde(default)]
    pub aspect_scope: AspectRatioScope,
    #[serde(default)]
    pub is_legacy: bool,
    #[serde(default)]
    pub is_custom: bool,
    pub accent_hex: String,
    pub badge: String,
    pub canvas: ProjectCanvas,
    pub is_beta: bool,
    pub default_duration_sec: u32,
    pub min_duration_sec: u32,
    pub max_duration_sec: u32,
    pub required_roles: Vec<RecipeSlotSpec>,
    pub editable_controls: Vec<String>,
    pub supported_render_capabilities: Vec<String>,
    pub filter_name: String,
    pub transition_name: String,
    pub music_title: String,
    pub caption_summary: String,
    pub zoom_summary: String,
    pub agent_creative_directives: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declarative: Option<DeclarativeTemplateRecipe>,
}

/// UniFFI-safe summary record displayed in the left Templates gallery.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct VideoTemplateSummary {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub category: TemplateCategory,
    pub slot_kind: TemplateSlotKind,
    pub aspect_scope: AspectRatioScope,
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub is_legacy: bool,
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub is_custom: bool,
    pub aspect_label: String,
    pub accent_hex: String,
    pub badge: String,
    pub filter_name: String,
    pub transition_name: String,
    pub music_title: String,
    pub caption_summary: String,
    pub zoom_summary: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "1.0"))]
    pub recipe_version: String,
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub is_beta: bool,
    #[cfg_attr(feature = "ffi", uniffi(default = ""))]
    pub editable_controls_csv: String,
    #[cfg_attr(feature = "ffi", uniffi(default = ""))]
    pub required_roles_summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Ready,
    Fallback,
    NeedsInput,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateEvidence {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub word_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocr_hits: Vec<String>,
    #[serde(default)]
    pub audio_rms: f64,
    #[serde(default)]
    pub visual_delta: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_similarity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_at_flicks: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_provenance: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecipeCandidate {
    pub candidate_id: String,
    pub role: String,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub score: f64,
    pub reason: String,
    pub evidence: CandidateEvidence,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhraseCue {
    pub word_id: String,
    pub source_flicks: i64,
    pub sound_id: Option<String>,
    pub punch_in: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedSlot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cue: Option<PhraseCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub instance_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub edited_start_flicks: i64,
    pub edited_end_flicks: i64,
    pub reason: String,
    pub evidence: CandidateEvidence,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<RecipeCandidate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedAudioPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_library_id: Option<String>,
    pub muted: bool,
    pub music_gain_db: f64,
    pub music_ducking_db: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_sfx_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_at_edited_flicks: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserve_pause_spans: Vec<(i64, i64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub let_original_sound_through_instance: Option<String>,
}

impl PlannedAudioPolicy {
    pub fn silent_voice_first() -> Self {
        Self {
            music_library_id: None,
            muted: true,
            music_gain_db: -22.0,
            music_ducking_db: -12.0,
            accent_sfx_id: None,
            accent_at_edited_flicks: None,
            preserve_pause_spans: vec![],
            let_original_sound_through_instance: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTemplatePlan {
    pub plan_id: String,
    pub template_id: String,
    pub template_name: String,
    pub recipe_version: String,
    pub base_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_fingerprints: Vec<String>,
    pub status: PlanStatus,
    pub fit_score: f64,
    pub fit_reason: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premise_line: Option<String>,
    pub slots: Vec<PlannedSlot>,
    pub audio_policy: PlannedAudioPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Persisted metadata on `Project` tracking the applied template & generated-item ownership.
/// Backward-compatible with all eight retired preset projects saved prior to T1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedTemplateRecord {
    pub template_id: String,
    pub template_name: String,
    pub applied_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub billboard_layers: BTreeMap<String, super::billboard::BillboardScene>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_audio_clip_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_overlay_ids: Vec<String>,
    #[serde(
        rename = "generatedTimedTextIds",
        alias = "generatedTextIds",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub generated_text_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_zoom_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_animation_scopes: Vec<ClipScope>,
    #[serde(
        rename = "generatedFilterScopes",
        alias = "generatedGradeSourceIds",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub generated_grade_source_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_transition_ids: Vec<String>,
    /// Tracks manual creator overrides so reapply/revise honors them without silently clobbering edits.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub manual_overrides: BTreeMap<String, String>,
}

impl AppliedTemplateRecord {
    pub fn validate(&self) -> Result<(), ModelError> {
        for (id, scene) in &self.billboard_layers {
            if !super::reel_styles::is_clip_style(&self.template_id)
                || !self.generated_instance_ids.contains(id)
            {
                return Err(ModelError::Invalid(
                    "Billboard layer has no owning occurrence",
                ));
            }
            scene.validate()?;
        }
        if self.template_id.trim().is_empty() || self.template_name.trim().is_empty() {
            return Err(ModelError::Invalid("applied template metadata is empty"));
        }
        Ok(())
    }
}

/// One composable template block applied to a project timeline (Hook, Body, Closing, Look, Audio, or FullReel).
/// Tracks exact generated layer IDs so individual blocks can be swapped or removed without touching sibling blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedTemplateBlock {
    pub block_id: String,
    pub template_id: String,
    pub template_name: String,
    pub slot_kind: TemplateSlotKind,
    #[serde(default)]
    pub placement: TemplatePlacement,
    pub applied_at: String,
    pub recipe_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    pub start_edited_flicks: i64,
    pub end_edited_flicks: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_audio_clip_ids: Vec<String>,
    #[serde(
        rename = "generatedTimedTextIds",
        alias = "generatedTextIds",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub generated_text_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_zoom_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_animation_scopes: Vec<ClipScope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_overlay_ids: Vec<String>,
    #[serde(
        rename = "generatedFilterScopes",
        alias = "generatedGradeSourceIds",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub generated_grade_source_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_transition_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub manual_overrides: BTreeMap<String, String>,
}

impl AppliedTemplateBlock {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.block_id.trim().is_empty()
            || self.template_id.trim().is_empty()
            || self.template_name.trim().is_empty()
        {
            return Err(ModelError::Invalid(
                "applied template block metadata is empty",
            ));
        }
        if self.end_edited_flicks < self.start_edited_flicks {
            return Err(ModelError::Invalid(
                "applied template block range is inverted",
            ));
        }
        Ok(())
    }
}

/// Request item inside `compose_video_templates` so users/agents can stack Hook + Body + Closing + Look + Audio.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeBlockRequest {
    pub template_id: String,
    #[serde(default)]
    pub placement: TemplatePlacement,
    #[serde(default)]
    pub hook_title: Option<String>,
    #[serde(default)]
    pub premise_line: Option<String>,
    #[serde(default)]
    pub mute_music: bool,
    #[serde(default)]
    pub selected_range: Option<super::recipe_planner::ExplicitRange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeTemplatesReceipt {
    pub parent_version_id: Option<String>,
    pub child_version_id: Option<String>,
    pub canvas: ProjectCanvas,
    pub blocks: Vec<AppliedTemplateBlock>,
    pub total_edited_flicks: i64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptSlotSpan {
    pub instance_id: String,
    pub role: String,
    pub source_id: String,
    pub source_start_flicks: i64,
    pub source_end_flicks: i64,
    pub edited_start_flicks: i64,
    pub edited_end_flicks: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Structured receipt returned by `apply_video_template` & `revise_video_template`.
/// Preserves compatible summary fields while adding occurrence spans, version IDs, and warnings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateExecutionReceipt {
    pub template_id: String,
    pub template_name: String,
    pub recipe_version: String,
    pub plan_id: String,
    pub mode: String,
    pub canvas: ProjectCanvas,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_version_id: Option<String>,
    pub pacing_cuts_added: usize,
    pub captions_enabled: bool,
    pub filter_preset_id: String,
    pub graded_sources: usize,
    pub transition_kind: Option<TransitionKind>,
    pub transitions_applied: usize,
    pub music_clip_added: bool,
    pub music_muted: bool,
    pub sfx_clips_added: usize,
    pub hook_text: String,
    pub hook_text_id: Option<String>,
    pub motion_animation_added: bool,
    pub zooms_added: usize,
    pub voice_polish_enabled: bool,
    pub slots: Vec<ReceiptSlotSpan>,
    pub generated_layer_ids: Vec<String>,
    pub warnings: Vec<String>,
    pub fit_reason: String,
    pub agent_follow_up_prompt: String,
}

fn normalize_text_weight(weight: u16) -> u16 {
    if weight >= 700 {
        700
    } else if weight >= 500 {
        600
    } else {
        400
    }
}

fn curated_text_style(
    family: TextFamily,
    weight: u16,
    size: f64,
    rgb: u32,
    uppercase: bool,
    shadow: f64,
) -> TimedTextStyle {
    TimedTextStyle {
        family,
        weight: normalize_text_weight(weight),
        size,
        foreground_rgb: rgb,
        alignment: TextAlignment::Center,
        background_opacity: 0.0,
        background_rgb: 0x0E1012,
        stroke_rgb: None,
        stroke_width: 0.0,
        shadow_opacity: shadow,
        uppercase,
        letter_spacing: if uppercase { 1.2 } else { 0.2 },
        corner_radius: 0.0,
        ..TimedTextStyle::default()
    }
}

fn curated_portrait_9x16_templates() -> Vec<VideoTemplate> {
    let caps = vec![
        "native_preview".into(),
        "native_mp4".into(),
        "mcp_mp4".into(),
        "composable_blocks".into(),
    ];
    vec![
        // 1. Hook: B&W -> Color Snap (Reel 13 #5)
        VideoTemplate {
            id: "bw_to_color_snap".into(),
            name: "B&W → Color Snap".into(),
            recipe_version: "1.0".into(),
            tagline: "Open monochrome, snap to full vibrant color on the beat.".into(),
            description: "Visual hook that starts desaturated black-and-white with bold top-third typography, then snaps into full color with an orange accent flip and camera-shutter flash SFX.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Hook,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#FF5500".into(),
            badge: "Hook".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 3,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "hook".into(),
                title: "Opening snap clip".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1800,
                max_duration_ms: 5000,
                text_policy: "Upper-third bold hook flipping from dark/white to vibrant Pulp orange on snap.".into(),
                audio_policy: "Camera click + quick flash SFX on the snap cut.".into(),
                fallback: "Split opening clip cleanly at 1.4s.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "B&W Contrast → Full Color".into(),
            transition_name: "Hard snap cut".into(),
            music_title: "Camera Click + Quick Flash SFX".into(),
            caption_summary: "Top-third bold snap title".into(),
            zoom_summary: "Wide upper negative space".into(),
            agent_creative_directives: "Place the snap cut right on a finger snap or strong beat (~1.3s), pair with sfx_camera_click + sfx_quick_flash, and flip title color to Pulp orange (#FF5500).".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 3200,
                bw_opener_ms: Some(1400),
                color: Some(DeclarativeColorAdjustments {
                    preset_id: Some("bw_contrast".into()),
                    intensity: 0.45,
                    ..Default::default()
                }),
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "B&W > color".into(),
                        start_fraction: 0.0,
                        end_fraction: 0.44,
                        x: 0.10,
                        y: 0.16,
                        width: 0.80,
                        style: curated_text_style(TextFamily::Sans, 800, 56.0, 0x111214, false, 0.25),
                    },
                    DeclarativeTextCue {
                        text: "B&W > color".into(),
                        start_fraction: 0.44,
                        end_fraction: 1.0,
                        x: 0.10,
                        y: 0.16,
                        width: 0.80,
                        style: curated_text_style(TextFamily::Sans, 800, 56.0, 0xFF5500, false, 0.40),
                    },
                ],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_camera_click".into(), offset_fraction: 0.43, on_every_cut: false, gain_db: -5.0 },
                    DeclarativeSfxCue { library_id: "sfx_quick_flash".into(), offset_fraction: 0.44, on_every_cut: false, gain_db: -7.5 },
                ],
                ..Default::default()
            }),
        },
        // 2. Hook: Gesture Word Pop (Reel 13 #3)
        VideoTemplate {
            id: "gesture_word_pop".into(),
            name: "Gesture Word Pop".into(),
            recipe_version: "1.0".into(),
            tagline: "Cumulative crisp white words popping in sync with gestures.".into(),
            description: "High-retention 3-second visual hook that builds a punchy headline word-by-word across the clean upper third, accented with crisp digital text & pop SFX.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Hook,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#FFFFFF".into(),
            badge: "Hook".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 3,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "hook".into(),
                title: "Speaker opening clip".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1800,
                max_duration_ms: 5000,
                text_policy: "3-beat cumulative uppercase white sans headline in top third.".into(),
                audio_policy: "Digital text ticks + crisp pop accent.".into(),
                fallback: "Use opening 3s of first portrait clip.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Neutral crisp".into(),
            transition_name: "Hard word pops".into(),
            music_title: "Digital Text + Hook Pop SFX".into(),
            caption_summary: "Cumulative word-by-word upper title".into(),
            zoom_summary: "Static wide framing".into(),
            agent_creative_directives: "Sync each word reveal to speaker gestures or syllable peaks across the first 3 seconds with sfx_digital_text and sfx_pop.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 3000,
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "THIS".into(),
                        start_fraction: 0.0,
                        end_fraction: 0.33,
                        x: 0.08,
                        y: 0.18,
                        width: 0.84,
                        style: curated_text_style(TextFamily::Sans, 900, 62.0, 0xFFFFFF, true, 0.45),
                    },
                    DeclarativeTextCue {
                        text: "THIS IS A".into(),
                        start_fraction: 0.33,
                        end_fraction: 0.66,
                        x: 0.08,
                        y: 0.18,
                        width: 0.84,
                        style: curated_text_style(TextFamily::Sans, 900, 62.0, 0xFFFFFF, true, 0.45),
                    },
                    DeclarativeTextCue {
                        text: "THIS IS A VISUAL HOOK".into(),
                        start_fraction: 0.66,
                        end_fraction: 1.0,
                        x: 0.08,
                        y: 0.18,
                        width: 0.84,
                        style: curated_text_style(TextFamily::Sans, 900, 60.0, 0xFFFFFF, true, 0.45),
                    },
                ],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_digital_text".into(), offset_fraction: 0.02, on_every_cut: false, gain_db: -8.0 },
                    DeclarativeSfxCue { library_id: "sfx_pop".into(), offset_fraction: 0.66, on_every_cut: false, gain_db: -6.0 },
                ],
                ..Default::default()
            }),
        },
        // 3. Hook: Swipe-Down Opener (Reel 13 #7)
        VideoTemplate {
            id: "swipe_down_hook".into(),
            name: "Swipe-Down Opener".into(),
            recipe_version: "1.0".into(),
            tagline: "High-visibility neon lime banner sweeping into the opener.".into(),
            description: "Stops scrolling with bold neon lime-yellow kinetic typography positioned cleanly in the upper-middle safe zone paired with a crisp woosh sweep.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Hook,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#D9F93D".into(),
            badge: "Hook".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 3,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "hook".into(),
                title: "Opening portrait shot".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1500,
                max_duration_ms: 4500,
                text_policy: "High-contrast neon lime-yellow uppercase banner.".into(),
                audio_policy: "Crisp short Woosh on entrance.".into(),
                fallback: "Use first 2.8s of clip.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Clean vibrant".into(),
            transition_name: "Swipe entrance".into(),
            music_title: "Woosh SFX".into(),
            caption_summary: "Neon lime-yellow opener title".into(),
            zoom_summary: "Centered eye-level lock".into(),
            agent_creative_directives: "Keep headline under 5 words in neon lime-yellow (#D9F93D) synced with sfx_whoosh at 0.05s.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 2800,
                text_cues: vec![DeclarativeTextCue {
                    text: "SWIPE DOWN VISUAL HOOK".into(),
                    start_fraction: 0.05,
                    end_fraction: 1.0,
                    x: 0.08,
                    y: 0.22,
                    width: 0.84,
                    style: curated_text_style(TextFamily::Sans, 900, 58.0, 0xD9F93D, true, 0.50),
                }],
                sfx_cues: vec![DeclarativeSfxCue {
                    library_id: "sfx_whoosh".into(),
                    offset_fraction: 0.02,
                    on_every_cut: false,
                    gain_db: -6.5,
                }],
                ..Default::default()
            }),
        },
        // 4. Hook: Prop Callout Lean-In (Reel 13 #4)
        VideoTemplate {
            id: "prop_callout_hook".into(),
            name: "Prop Callout Lean-In".into(),
            recipe_version: "1.0".into(),
            tagline: "Smooth spring punch-in with a bold upper-corner callout.".into(),
            description: "Creates instant pattern-interrupt curiosity by punching 1.18× into the speaker or prop with a stacked color-matched corner label and Nextel chirp accent.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Hook,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#22C55E".into(),
            badge: "Hook".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 3,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "hook".into(),
                title: "Close-up hook shot".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1600,
                max_duration_ms: 4500,
                text_policy: "Upper-left stacked prop/topic callout.".into(),
                audio_policy: "Nextel 2-tone chirp on callout entry.".into(),
                fallback: "Apply smooth spring 1.18x zoom to opening clip.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Crisp daylight".into(),
            transition_name: "Spring punch-in".into(),
            music_title: "Nextel Chirp SFX".into(),
            caption_summary: "Upper-left stacked callout".into(),
            zoom_summary: "1.18× smooth spring lean-in".into(),
            agent_creative_directives: "Punch 1.18× toward the speaker/prop with a 2–3 line corner callout and sfx_nextel chirp.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 3000,
                zoom_scale: Some(1.18),
                text_cues: vec![DeclarativeTextCue {
                    text: "MIC ON RANDOM OBJECT".into(),
                    start_fraction: 0.08,
                    end_fraction: 1.0,
                    x: 0.06,
                    y: 0.14,
                    width: 0.56,
                    style: TimedTextStyle {
                        alignment: TextAlignment::Left,
                        ..curated_text_style(TextFamily::Sans, 800, 48.0, 0x22C55E, true, 0.45)
                    },
                }],
                sfx_cues: vec![DeclarativeSfxCue {
                    library_id: "sfx_nextel".into(),
                    offset_fraction: 0.08,
                    on_every_cut: false,
                    gain_db: -7.5,
                }],
                ..Default::default()
            }),
        },
        // 5. Hook: Hand-Wipe Mask Reveal (Reels 2, 3)
        VideoTemplate {
            id: "hand_wipe_reveal".into(),
            name: "Hand-Wipe Reveal".into(),
            recipe_version: "1.0".into(),
            tagline: "Fast in-camera wipe opening directly into the action.".into(),
            description: "Bridges your intro shot straight into your hero scene using a tight directional wipe transition synced with a crisp whoosh sweep.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Hook,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#E51A1A".into(),
            badge: "Hook".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 3,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "hook".into(),
                title: "Intro wipe + reveal clips".into(),
                min_count: 1,
                max_count: 2,
                min_duration_ms: 1500,
                max_duration_ms: 5000,
                text_policy: "Minimal bottom-center syllable or opener cue.".into(),
                audio_policy: "Woosh SFX right across the wipe seam.".into(),
                fallback: "Split clip into intro + reveal with WipeLeft seam.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Neutral contrast".into(),
            transition_name: "Wipe Left (220ms)".into(),
            music_title: "Woosh SFX".into(),
            caption_summary: "Minimal bottom rhythm cue".into(),
            zoom_summary: "Center-locked framing".into(),
            agent_creative_directives: "Align the WipeLeft transition directly on the creator's hand-wipe motion and drop sfx_whoosh across the seam.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 3000,
                beat_slice_ms: Some(1500),
                max_slices: 2,
                transition_kind: Some(TransitionKind::WipeLeft),
                transition_ms: 220,
                text_cues: vec![DeclarativeTextCue {
                    text: "READY?".into(),
                    start_fraction: 0.0,
                    end_fraction: 0.5,
                    x: 0.20,
                    y: 0.78,
                    width: 0.60,
                    style: curated_text_style(TextFamily::Serif, 600, 44.0, 0xFFFFFF, false, 0.55),
                }],
                sfx_cues: vec![DeclarativeSfxCue {
                    library_id: "sfx_whoosh".into(),
                    offset_fraction: 0.45,
                    on_every_cut: true,
                    gain_db: -6.0,
                }],
                ..Default::default()
            }),
        },
        // 6. Body: Beat-Sync Blackout Strobe (Reels 2, 3)
        VideoTemplate {
            id: "beat_sync_strobe".into(),
            name: "Beat-Sync Blackout Strobe".into(),
            recipe_version: "1.0".into(),
            tagline: "Rapid beat-sliced cuts alternating with punchy blackout strobes.".into(),
            description: "High-energy gym/action montage modeled on fast-cut hip-hop edits: rapid beat slices, Dip-to-Black percussion strobes, center-locked framing, riser + metal hit SFX, and upbeat music.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Body,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#E51A1A".into(),
            badge: "Body".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 6,
            min_duration_sec: 3,
            max_duration_sec: 14,
            required_roles: vec![RecipeSlotSpec {
                role: "body".into(),
                title: "Action angles (1–8 clips)".into(),
                min_count: 1,
                max_count: 8,
                min_duration_ms: 2500,
                max_duration_ms: 14000,
                text_policy: "Tiny bottom beat cues building to bold crimson hero word.".into(),
                audio_policy: "Upbeat Creator bed + Riser & Metal Hit accents.".into(),
                fallback: "Auto-slice single clip across 8 energetic beats.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Punchy contrast".into(),
            transition_name: "Dip to Black strobe (160ms)".into(),
            music_title: "Upbeat Creator + Riser & Metal Hit".into(),
            caption_summary: "Crimson & white beat callouts".into(),
            zoom_summary: "Center-locked multi-angle cuts".into(),
            agent_creative_directives: "Keep subject dead-center across rapid beat slices, pair blackout strobes with DipToBlack transitions, and layer sfx_riser into sfx_metal_hit on the drop.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 5600,
                beat_slice_ms: Some(700),
                max_slices: 8,
                blackout_strobe: true,
                transition_kind: Some(TransitionKind::DipToBlack),
                transition_ms: 160,
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "LOCK IN".into(),
                        start_fraction: 0.0,
                        end_fraction: 0.4,
                        x: 0.16,
                        y: 0.80,
                        width: 0.68,
                        style: curated_text_style(TextFamily::Serif, 600, 40.0, 0xFBE8C2, false, 0.55),
                    },
                    DeclarativeTextCue {
                        text: "BEAT DROP".into(),
                        start_fraction: 0.6,
                        end_fraction: 1.0,
                        x: 0.08,
                        y: 0.24,
                        width: 0.84,
                        style: curated_text_style(TextFamily::Sans, 900, 74.0, 0xE51A1A, true, 0.55),
                    },
                ],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_riser".into(), offset_fraction: 0.35, on_every_cut: false, gain_db: -8.0 },
                    DeclarativeSfxCue { library_id: "sfx_metal_hit".into(), offset_fraction: 0.60, on_every_cut: false, gain_db: -5.5 },
                ],
                music_library_id: Some("upbeat_creator".into()),
                music_gain_db: -14.0,
                music_ducking_db: -8.0,
                ..Default::default()
            }),
        },
        // 7. Body: Editorial Red & White Montage (Reels 2, 4)
        VideoTemplate {
            id: "editorial_red_white".into(),
            name: "Editorial Red & White Montage".into(),
            recipe_version: "1.0".into(),
            tagline: "Mixed crimson sans + white serif kinetic titles over multi-angle cuts.".into(),
            description: "Alternates understated white serif connector lines with massive bold crimson punchline words across fast multi-angle clips and sweeping cinematic whooshes.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Body,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#DC2626".into(),
            badge: "Body".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 6,
            min_duration_sec: 3,
            max_duration_sec: 15,
            required_roles: vec![RecipeSlotSpec {
                role: "body".into(),
                title: "Multi-angle showcase clips".into(),
                min_count: 1,
                max_count: 6,
                min_duration_ms: 3000,
                max_duration_ms: 15000,
                text_policy: "Mixed Serif white connectors + ultra-bold Crimson Sans punchlines.".into(),
                audio_policy: "Cinematic Whoosh on angle jumps + Studio Groove bed.".into(),
                fallback: "Slice available clip into 4 dynamic rhythmic angles.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Crisp monochrome-friendly contrast".into(),
            transition_name: "Smooth Blur / Hard beat cuts".into(),
            music_title: "Studio Groove + Cinematic Woosh".into(),
            caption_summary: "Red Sans + White Serif kinetic pairing".into(),
            zoom_summary: "Dynamic medium/wide rotation".into(),
            agent_creative_directives: "Pair thin white Serif words with massive crimson (#E51A1A) Sans punch words and place sfx_cinematic_whoosh on hero angle changes.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 6000,
                beat_slice_ms: Some(1500),
                max_slices: 4,
                transition_kind: Some(TransitionKind::SmoothBlur),
                transition_ms: 180,
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "On the".into(),
                        start_fraction: 0.0,
                        end_fraction: 0.25,
                        x: 0.14,
                        y: 0.76,
                        width: 0.72,
                        style: curated_text_style(TextFamily::Serif, 500, 46.0, 0xFFFFFF, false, 0.50),
                    },
                    DeclarativeTextCue {
                        text: "GAMBLE".into(),
                        start_fraction: 0.25,
                        end_fraction: 0.55,
                        x: 0.06,
                        y: 0.18,
                        width: 0.88,
                        style: curated_text_style(TextFamily::Sans, 900, 78.0, 0xE51A1A, true, 0.55),
                    },
                    DeclarativeTextCue {
                        text: "Check me".into(),
                        start_fraction: 0.55,
                        end_fraction: 0.80,
                        x: 0.14,
                        y: 0.76,
                        width: 0.72,
                        style: curated_text_style(TextFamily::Serif, 500, 44.0, 0xFBE8C2, false, 0.50),
                    },
                    DeclarativeTextCue {
                        text: "LEVEL UP".into(),
                        start_fraction: 0.80,
                        end_fraction: 1.0,
                        x: 0.06,
                        y: 0.18,
                        width: 0.88,
                        style: curated_text_style(TextFamily::Sans, 900, 74.0, 0xE51A1A, true, 0.55),
                    },
                ],
                sfx_cues: vec![DeclarativeSfxCue {
                    library_id: "sfx_cinematic_whoosh".into(),
                    offset_fraction: 0.24,
                    on_every_cut: false,
                    gain_db: -6.5,
                }],
                music_library_id: Some("studio_groove".into()),
                music_gain_db: -16.0,
                music_ducking_db: -10.0,
                ..Default::default()
            }),
        },
        // 8. Body: 5-Panel Bento Vibe Grid (Reel 11)
        VideoTemplate {
            id: "bento_vibe_grid".into(),
            name: "5-Panel Bento Vibe Grid".into(),
            recipe_version: "1.0".into(),
            tagline: "Asymmetric 5-card rounded aesthetic video collage on black gutters.".into(),
            description: "Arranges your clips into an asymmetric 3-row rounded-corner Bento grid (top wide, middle tall + 2 stacked cards, bottom wide) over clean black gutters with warm Lo-Fi audio and shine glint.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Body,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#F59E0B".into(),
            badge: "Body".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 7,
            min_duration_sec: 4,
            max_duration_sec: 15,
            required_roles: vec![RecipeSlotSpec {
                role: "body".into(),
                title: "Aesthetic lifestyle clips (1–5)".into(),
                min_count: 1,
                max_count: 5,
                min_duration_ms: 4000,
                max_duration_ms: 15000,
                text_policy: "Clean visual collage — optional subtle header.".into(),
                audio_policy: "Lo-Fi Drift bed + Shine sparkle entrance.".into(),
                fallback: "Reuses clips cleanly across all 5 rounded Bento slots when <5 clips imported.".into(),
            }],
            editable_controls: vec!["mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Warm Film".into(),
            transition_name: "Simultaneous 5-panel Bento".into(),
            music_title: "Lo-Fi Drift + Shine SFX".into(),
            caption_summary: "Clean borderless Bento collage".into(),
            zoom_summary: "5-card asymmetric rounded grid".into(),
            agent_creative_directives: "Populate the 5 asymmetric rounded MediaOverlay panels with contrasting wide/detail shots, keep pure black gutters clean, and pair with lofi_drift + sfx_shine.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 7000,
                bento_grid_panels: Some(5),
                color: Some(DeclarativeColorAdjustments {
                    preset_id: Some("warm_film".into()),
                    intensity: 0.45,
                    ..Default::default()
                }),
                sfx_cues: vec![DeclarativeSfxCue {
                    library_id: "sfx_shine".into(),
                    offset_fraction: 0.04,
                    on_every_cut: false,
                    gain_db: -8.0,
                }],
                music_library_id: Some("lofi_drift".into()),
                music_gain_db: -15.0,
                music_ducking_db: -10.0,
                ..Default::default()
            }),
        },
        // 9. Body: 0.4s Match-Cut Teleport (Reel 12)
        VideoTemplate {
            id: "match_cut_teleport".into(),
            name: "0.4s Match-Cut Teleport".into(),
            recipe_version: "1.0".into(),
            tagline: "Clockwork 0.4-second multi-location stride cuts with momentum.".into(),
            description: "Slices multi-location clips into exact 0.4s match-cut bursts with energetic Zoom-In momentum, mechanical bicycle-chain spin SFX, and clean cinema framing.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Body,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#38BDF8".into(),
            badge: "Body".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 4,
            min_duration_sec: 2,
            max_duration_sec: 10,
            required_roles: vec![RecipeSlotSpec {
                role: "body".into(),
                title: "Location match-cut clips".into(),
                min_count: 1,
                max_count: 10,
                min_duration_ms: 2000,
                max_duration_ms: 10000,
                text_policy: "Minimal centered serif line over tracked subject.".into(),
                audio_policy: "Bicycle Chain ratchet + Woosh accents.".into(),
                fallback: "Creates 8 rapid 0.4s rhythmic cuts across available clips.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Crisp Daylight".into(),
            transition_name: "Zoom In (150ms) / 0.4s cuts".into(),
            music_title: "Upbeat Creator + Bicycle Chain SFX".into(),
            caption_summary: "Minimal lowercase serif quote".into(),
            zoom_summary: "Center-aligned subject lock".into(),
            agent_creative_directives: "Keep each location slice to ~0.40s aligned on the subject's torso/head center, with tiny centered white serif quote and sfx_bicycle_chain.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 3200,
                beat_slice_ms: Some(400),
                max_slices: 8,
                transition_kind: Some(TransitionKind::ZoomIn),
                transition_ms: 150,
                text_cues: vec![DeclarativeTextCue {
                    text: "you can do it.".into(),
                    start_fraction: 0.0,
                    end_fraction: 1.0,
                    x: 0.18,
                    y: 0.47,
                    width: 0.64,
                    style: curated_text_style(TextFamily::Serif, 400, 32.0, 0xFFFFFF, false, 0.55),
                }],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_bicycle_chain".into(), offset_fraction: 0.0, on_every_cut: false, gain_db: -7.0 },
                    DeclarativeSfxCue { library_id: "sfx_whoosh".into(), offset_fraction: 0.5, on_every_cut: false, gain_db: -7.5 },
                ],
                music_library_id: Some("upbeat_creator".into()),
                music_gain_db: -15.0,
                music_ducking_db: -10.0,
                ..Default::default()
            }),
        },
        // 10. Closing: Tripod Pose Drop Finale (Reels 2, 4)
        VideoTemplate {
            id: "tripod_pose_drop".into(),
            name: "Tripod Pose Drop Finale".into(),
            recipe_version: "1.0".into(),
            tagline: "0.4s rapid pose/outfit climax hitting a crimson punchline & blackout.".into(),
            description: "Locks onto a 4-beat finale sequence (~0.4s per pose) with escalating crimson sans-serif punchline typography, heavy metal impact SFX, and an abrupt Dip-to-Black finish.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Closing,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#EF4444".into(),
            badge: "Closing".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 2,
            min_duration_sec: 2,
            max_duration_sec: 5,
            required_roles: vec![RecipeSlotSpec {
                role: "closing".into(),
                title: "Finale pose / payoff clip".into(),
                min_count: 1,
                max_count: 4,
                min_duration_ms: 1400,
                max_duration_ms: 5000,
                text_policy: "Escalating crimson uppercase punchlines across 4 rapid beats.".into(),
                audio_policy: "Metal Hit slam on final pose before hard black.".into(),
                fallback: "Slices closing 1.6s into 4 clockwork 0.4s beats.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "High contrast rim".into(),
            transition_name: "Hard beats → Dip to Black".into(),
            music_title: "Metal Hit + Quick Flash SFX".into(),
            caption_summary: "Escalating crimson finale words".into(),
            zoom_summary: "Locked tripod framing".into(),
            agent_creative_directives: "Cut on exact 0.39–0.40s intervals across the final 4 poses, escalate bold red text behind/above shoulders, trigger sfx_metal_hit on the climax, and cut cleanly to black.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 1600,
                beat_slice_ms: Some(400),
                max_slices: 4,
                transition_kind: Some(TransitionKind::DipToBlack),
                transition_ms: 150,
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "READY".into(),
                        start_fraction: 0.0,
                        end_fraction: 0.25,
                        x: 0.10,
                        y: 0.18,
                        width: 0.80,
                        style: curated_text_style(TextFamily::Sans, 900, 72.0, 0xE51A1A, true, 0.55),
                    },
                    DeclarativeTextCue {
                        text: "SET".into(),
                        start_fraction: 0.25,
                        end_fraction: 0.50,
                        x: 0.10,
                        y: 0.18,
                        width: 0.80,
                        style: curated_text_style(TextFamily::Sans, 900, 76.0, 0xE51A1A, true, 0.55),
                    },
                    DeclarativeTextCue {
                        text: "DROP".into(),
                        start_fraction: 0.50,
                        end_fraction: 0.75,
                        x: 0.10,
                        y: 0.18,
                        width: 0.80,
                        style: curated_text_style(TextFamily::Sans, 900, 80.0, 0xE51A1A, true, 0.55),
                    },
                    DeclarativeTextCue {
                        text: "DONE.".into(),
                        start_fraction: 0.75,
                        end_fraction: 1.0,
                        x: 0.08,
                        y: 0.18,
                        width: 0.84,
                        style: curated_text_style(TextFamily::Sans, 900, 88.0, 0xE51A1A, true, 0.60),
                    },
                ],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_quick_flash".into(), offset_fraction: 0.50, on_every_cut: false, gain_db: -6.5 },
                    DeclarativeSfxCue { library_id: "sfx_metal_hit".into(), offset_fraction: 0.75, on_every_cut: false, gain_db: -5.0 },
                ],
                ..Default::default()
            }),
        },
        // 11. Closing: Before -> After Stat Card (Reel 1)
        VideoTemplate {
            id: "stat_reveal_card".into(),
            name: "Before → After Stat Card".into(),
            recipe_version: "1.0".into(),
            tagline: "Clean transformation payoff with butter-yellow justified hero stats.".into(),
            description: "Inspired by viral running/fitness transformations: holds clean outdoor/after reveal then snaps a two-tier butter-yellow (#FFF3B0) justified stat lockup into the upper negative space with Counter + Shine SFX.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Closing,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#FFF3B0".into(),
            badge: "Closing".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 4,
            min_duration_sec: 2,
            max_duration_sec: 8,
            required_roles: vec![RecipeSlotSpec {
                role: "closing".into(),
                title: "After reveal clip".into(),
                min_count: 1,
                max_count: 2,
                min_duration_ms: 2000,
                max_duration_ms: 8000,
                text_policy: "Two-tier butter-yellow (#FFF3B0) justified stat card in upper third.".into(),
                audio_policy: "Counter ticks + Shine shimmer on stat pop.".into(),
                fallback: "Places stat card over final 4s reveal shot.".into(),
            }],
            editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Crisp Daylight HDR".into(),
            transition_name: "Hard reveal snap".into(),
            music_title: "Counter + Shine SFX".into(),
            caption_summary: "Butter-yellow justified hero stat card".into(),
            zoom_summary: "Clean sky/wall upper negative space".into(),
            agent_creative_directives: "Keep the first 0.6s of the payoff clean, then snap in the butter-yellow (#FFF3B0) justified stat lockup in the upper third synced with sfx_counter and sfx_shine.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 4200,
                text_cues: vec![
                    DeclarativeTextCue {
                        text: "6:32/KM   52:15".into(),
                        start_fraction: 0.16,
                        end_fraction: 1.0,
                        x: 0.16,
                        y: 0.13,
                        width: 0.68,
                        style: curated_text_style(TextFamily::Sans, 900, 30.0, 0xFFF3B0, true, 0.35),
                    },
                    DeclarativeTextCue {
                        text: "8KM".into(),
                        start_fraction: 0.16,
                        end_fraction: 1.0,
                        x: 0.12,
                        y: 0.18,
                        width: 0.76,
                        style: curated_text_style(TextFamily::Sans, 900, 96.0, 0xFFF3B0, true, 0.35),
                    },
                ],
                sfx_cues: vec![
                    DeclarativeSfxCue { library_id: "sfx_counter".into(), offset_fraction: 0.12, on_every_cut: false, gain_db: -7.5 },
                    DeclarativeSfxCue { library_id: "sfx_shine".into(), offset_fraction: 0.25, on_every_cut: false, gain_db: -7.0 },
                ],
                ..Default::default()
            }),
        },
        // 12. Look: Dark Gym Cinema Grade (Reel 7 @alirajabipro)
        VideoTemplate {
            id: "dark_gym_cinema".into(),
            name: "Dark Gym Cinema Grade".into(),
            recipe_version: "1.0".into(),
            tagline: "Crushed blacks, +17 contrast, warm skin highlights & sharp punch.".into(),
            description: "Non-destructive cinematic grading layer inspired by pro CapCut gym edits (Journey mood, Contrast +17, Clarity +11, Temp +9, Sharp +37). Layers cleanly on top of any Hook/Body/Closing stack.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Look,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#F59E0B".into(),
            badge: "Look".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 10,
            min_duration_sec: 2,
            max_duration_sec: 60,
            required_roles: vec![RecipeSlotSpec {
                role: "look".into(),
                title: "Applies to all clips".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1000,
                max_duration_ms: 60000,
                text_policy: "No text added — pure non-destructive grade layer.".into(),
                audio_policy: "Preserves existing audio & SFX.".into(),
                fallback: "Applies directly across all project sources.".into(),
            }],
            editable_controls: vec!["adjust_intensity".into()],
            supported_render_capabilities: caps.clone(),
            filter_name: "Moody Noir (+17 contrast, +450K warm)".into(),
            transition_name: "Non-destructive look layer".into(),
            music_title: "Preserves existing audio".into(),
            caption_summary: "Preserves existing titles".into(),
            zoom_summary: "Preserves framing".into(),
            agent_creative_directives: "Layer this non-destructive Dark Gym Cinema look over flat/Log or indoor workout clips without altering cuts or audio.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 10000,
                color: Some(DeclarativeColorAdjustments {
                    preset_id: Some("moody_noir".into()),
                    intensity: 0.78,
                    brightness: -0.08,
                    contrast: 0.17,
                    saturation: 0.04,
                    temperature: 450.0,
                    clarity: 0.11,
                    sharpness: 0.37,
                }),
                ..Default::default()
            }),
        },
        // 13. Look: Teal & Orange Cinema Letterbox (Reel 6 @_jojolifts)
        VideoTemplate {
            id: "teal_orange_letterbox".into(),
            name: "Teal & Orange Cinema Letterbox".into(),
            recipe_version: "1.0".into(),
            tagline: "Moody DSLR teal-and-orange grade with 16:9 letterbox framing in 9:16.".into(),
            description: "Applies rich cool cyan shadows and warm skin tones paired with widescreen 16:9 cinema letterboxing inside your 9:16 Reel—ideal for cinematic storytelling & gym films.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::Look,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: "#06B6D4".into(),
            badge: "Look".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 12,
            min_duration_sec: 2,
            max_duration_sec: 60,
            required_roles: vec![RecipeSlotSpec {
                role: "look".into(),
                title: "Applies to all clips".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 1000,
                max_duration_ms: 60000,
                text_policy: "No text added — pure cinema look & letterbox layer.".into(),
                audio_policy: "Preserves existing audio & SFX.".into(),
                fallback: "Applies cinema_teal grade and Fit letterbox across all clips.".into(),
            }],
            editable_controls: vec!["adjust_intensity".into()],
            supported_render_capabilities: caps,
            filter_name: "Cinema Teal & Orange".into(),
            transition_name: "Non-destructive look layer".into(),
            music_title: "Preserves existing audio".into(),
            caption_summary: "Preserves existing titles".into(),
            zoom_summary: "16:9 cinema letterbox in 9:16".into(),
            agent_creative_directives: "Layer cinema_teal grading and 16:9 Fit letterboxing non-destructively over any 9:16 edit.".into(),
            declarative: Some(DeclarativeTemplateRecipe {
                target_duration_ms: 12000,
                letterbox_16x9: true,
                color: Some(DeclarativeColorAdjustments {
                    preset_id: Some("cinema_teal".into()),
                    intensity: 0.85,
                    brightness: -0.05,
                    contrast: 0.14,
                    saturation: 0.08,
                    temperature: 220.0,
                    clarity: 0.08,
                    sharpness: 0.20,
                }),
                ..Default::default()
            }),
        },
    ]
}

/// Older copied legacy Reel recipes (`show_result_first`, `one_line_one_moment`, `before_after`,
/// plus `month_in_moments` when `include_beta = true`), kept deprioritized at the bottom (`is_legacy = true`).
fn legacy_specs(include_beta: bool) -> Vec<VideoTemplate> {
    let mut list = vec![
        // 1. Show the result first (Hero recipe)
        VideoTemplate {
            id: "show_result_first".into(),
            name: "Show the result first".into(),
            recipe_version: "1.0".into(),
            tagline: "Open on the payoff, then show how you got there.".into(),
            description: "Finds the working outcome in your screen recording or build demo, opens on 0.9–1.8 s of proof, cuts back to the failing state, walks through two distinct real actions, and replays the outcome long enough to read—without duplicating source media or repeating the opener label.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::FullReel,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: true,
            is_custom: false,
            accent_hex: "#FF5500".into(),
            badge: "Hero".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 16,
            min_duration_sec: 8,
            max_duration_sec: 28,
            required_roles: vec![
                RecipeSlotSpec {
                    role: "opening_proof".into(),
                    title: "Opening proof".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 900,
                    max_duration_ms: 1800,
                    text_policy: "Instance-only opener label; must not reappear on final proof.".into(),
                    audio_policy: "Preserve voice boundaries; optional quiet instrumental pulse.".into(),
                    fallback: "Offer chronological walkthrough when no verifiable outcome exists.".into(),
                },
                RecipeSlotSpec {
                    role: "starting_state".into(),
                    title: "Starting state".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 1500,
                    max_duration_ms: 3500,
                    text_policy: "Action labels only when needed.".into(),
                    audio_policy: "Preserve original audio.".into(),
                    fallback: "Use earliest distinct pre-fix frame.".into(),
                },
                RecipeSlotSpec {
                    role: "action_1".into(),
                    title: "First action".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 1500,
                    max_duration_ms: 5000,
                    text_policy: "Keep UI control readable.".into(),
                    audio_policy: "Keep click/contact in sync.".into(),
                    fallback: "Offer shorter variation if only one action exists.".into(),
                },
                RecipeSlotSpec {
                    role: "action_2".into(),
                    title: "Second action".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 1500,
                    max_duration_ms: 5000,
                    text_policy: "Keep UI control readable.".into(),
                    audio_policy: "Keep click/contact in sync.".into(),
                    fallback: "Offer shorter 1-action variation without fabricating a second step.".into(),
                },
                RecipeSlotSpec {
                    role: "final_proof".into(),
                    title: "Final proof".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 2500,
                    max_duration_ms: 6000,
                    text_policy: "Readable outcome; opener label must not reappear.".into(),
                    audio_policy: "Let final voice/outcome play cleanly.".into(),
                    fallback: "Hold outcome frame to minimum reading time.".into(),
                },
            ],
            editable_controls: vec![
                "replace_opener".into(),
                "extend_proof".into(),
                "mute_music".into(),
                "edit_opener_label".into(),
            ],
            supported_render_capabilities: vec![
                "native_preview".into(),
                "native_mp4".into(),
                "mcp_mp4".into(),
                "occurrence_sequence".into(),
                "speech_ducking".into(),
            ],
            filter_name: "Neutral (source preserved)".into(),
            transition_name: "Hard cuts".into(),
            music_title: "Optional Ambient Pulse (mutable)".into(),
            caption_summary: "Readable UI + voice-safe captions".into(),
            zoom_summary: "Readable 9:16 proof framing".into(),
            agent_creative_directives: "Open on the real working outcome, cut back to the visible failure, show two distinct real actions, and return to a readable final payoff. Offer opener replacement or music mute without touching the parent version.".into(),
            declarative: None,
        },
        // 2. One line, one moment
        VideoTemplate {
            id: "one_line_one_moment".into(),
            name: "One line, one moment".into(),
            recipe_version: "1.0".into(),
            tagline: "Hold one shot. Let a single line tell the story.".into(),
            description: "Reaction mode preserves the intentional pause and holds the reaction ~1 s on a stable 6–12 s medium shot with neutral skin. Spoken mode keeps one 15–35 s claim voice-first with a pinned premise separate from phrase captions.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::FullReel,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: true,
            is_custom: false,
            accent_hex: "#FBE8C2".into(),
            badge: "Moment".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 9,
            min_duration_sec: 4,
            max_duration_sec: 35,
            required_roles: vec![RecipeSlotSpec {
                role: "moment".into(),
                title: "Single moment or claim".into(),
                min_count: 1,
                max_count: 1,
                min_duration_ms: 4000,
                max_duration_ms: 35000,
                text_policy: "Complete premise visible on frame 0; separate from transcript captions.".into(),
                audio_policy: "Original voice first; disable automatic pause removal in reaction span.".into(),
                fallback: "Request a manual range and premise line or offer another recipe.".into(),
            }],
            editable_controls: vec![
                "edit_premise_line".into(),
                "select_moment_range".into(),
                "mute_music".into(),
            ],
            supported_render_capabilities: vec![
                "native_preview".into(),
                "native_mp4".into(),
                "mcp_mp4".into(),
                "occurrence_sequence".into(),
                "speech_ducking".into(),
            ],
            filter_name: "Neutral skin".into(),
            transition_name: "Single continuous shot".into(),
            music_title: "Voice-first / optional soft pulse".into(),
            caption_summary: "Pinned premise + optional captions".into(),
            zoom_summary: "Stable medium framing".into(),
            agent_creative_directives: "Preserve the intentional pause in reaction footage, show the complete premise on the first frame, keep skin neutral, and never cut out the comedic/emotional silence.".into(),
            declarative: None,
        },
        // 3. Before → after
        VideoTemplate {
            id: "before_after".into(),
            name: "Before → after".into(),
            recipe_version: "1.0".into(),
            tagline: "Match two frames so the change is easy to see.".into(),
            description: "Establishes the before state for 2–3 s, places the cut and optional contact accent on the visible change frame, and holds the after state long enough to inspect—preserving the true color/visual difference and offering an explicit sequential comparison if framing mismatches.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::FullReel,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: true,
            is_custom: false,
            accent_hex: "#22C55E".into(),
            badge: "Compare".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 9,
            min_duration_sec: 5,
            max_duration_sec: 14,
            required_roles: vec![
                RecipeSlotSpec {
                    role: "before_state".into(),
                    title: "Before state".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 2000,
                    max_duration_ms: 3500,
                    text_policy: "Short 'Before' label scoped to before instance.".into(),
                    audio_policy: "Clean lead-in to contact frame.".into(),
                    fallback: "Return missing requirement when only one state exists.".into(),
                },
                RecipeSlotSpec {
                    role: "after_state".into(),
                    title: "After state".into(),
                    min_count: 1,
                    max_count: 1,
                    min_duration_ms: 2500,
                    max_duration_ms: 6000,
                    text_policy: "Short 'After' label scoped to after instance.".into(),
                    audio_policy: "Optional transient-aligned contact accent.".into(),
                    fallback: "Explicitly labeled sequential comparison if framing mismatches.".into(),
                },
            ],
            editable_controls: vec![
                "change_cut_frame".into(),
                "mute_music".into(),
                "edit_labels".into(),
            ],
            supported_render_capabilities: vec![
                "native_preview".into(),
                "native_mp4".into(),
                "mcp_mp4".into(),
                "occurrence_sequence".into(),
                "transient_sfx_alignment".into(),
            ],
            filter_name: "Matched exposure (difference preserved)".into(),
            transition_name: "Contact-frame hard cut".into(),
            music_title: "Optional Lo-Fi + Contact Accent".into(),
            caption_summary: "Short Before / After instance labels".into(),
            zoom_summary: "Stabilized visual anchor".into(),
            agent_creative_directives: "Verify comparable framing and shared anchor, align the cut and optional accent to the visible contact transient, preserve the demonstrated difference, and offer an explicit sequential comparison when framing differs.".into(),
            declarative: None,
        },
    ];

    if include_beta {
        // 4. Seasonal Beta: My month in moments
        list.push(VideoTemplate {
            id: BETA_VIDEO_TEMPLATE_ID.into(),
            name: "My month in moments".into(),
            recipe_version: "1.0-beta".into(),
            tagline: "Chronological musical montage of 4+ real moments with verified dates or an honest undated flow".into(),
            description: "Orders four or more distinct moments across 12–22 s on musical phrase cuts, holds the closing scene longer, lets one original sound moment breathe through, and verifies capture-date provenance before showing calendar labels.".into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::FullReel,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: true,
            is_custom: false,
            accent_hex: "#A855F7".into(),
            badge: "Beta".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: true,
            default_duration_sec: 16,
            min_duration_sec: 10,
            max_duration_sec: 24,
            required_roles: vec![RecipeSlotSpec {
                role: "moments".into(),
                title: "Four or more distinct moments".into(),
                min_count: 4,
                max_count: 12,
                min_duration_ms: 1400,
                max_duration_ms: 4500,
                text_policy: "Anchored calendar date labels only when date provenance is trustworthy.".into(),
                audio_policy: "Musical phrase cuts; let one original sound moment through.".into(),
                fallback: "Switch to undated montage on export-time conflicts; ask for more footage if <4 moments.".into(),
            }],
            editable_controls: vec![
                "remove_moment".into(),
                "reorder_moments".into(),
                "mute_music".into(),
                "supply_dates".into(),
            ],
            supported_render_capabilities: vec![
                "native_preview".into(),
                "native_mp4".into(),
                "mcp_mp4".into(),
                "occurrence_sequence".into(),
            ],
            filter_name: "Consistent light grade".into(),
            transition_name: "Musical phrase cuts".into(),
            music_title: "Upbeat Creator (phrase-synced)".into(),
            caption_summary: "Verified calendar date labels (or undated)".into(),
            zoom_summary: "Mix wide, detail & reaction".into(),
            agent_creative_directives: "Check asset-level date provenance before displaying calendar labels. Fall back honestly to an undated montage if timestamps merely reflect export time, and request more footage if fewer than 4 distinct moments exist.".into(),
            declarative: None,
        });
    }

    list
}

/// Active video template specs:
/// 1) 13 curated 9:16 composable Reel templates (Hooks, Bodies, Closings, Looks),
/// 2) 8 native portrait clip styles (Layercut, Billboard, Spiral, Eclipse, Wine, Aurora, Explainer, Retro),
/// 3) user/agent-saved Custom Templates,
/// 4) 3 older legacy recipes (`is_legacy = true`) deprioritized all the way to the bottom
///    (plus `month_in_moments` when `include_beta = true`).
pub fn builtin_video_template_specs_with_beta(include_beta: bool) -> Vec<VideoTemplate> {
    let mut list = curated_portrait_9x16_templates();
    list.extend(super::reel_styles::catalog());
    list.extend(super::custom_templates::load_custom_templates());
    list.extend(legacy_specs(include_beta));
    list
}

/// Active specs respecting the runtime beta flag.
pub fn builtin_video_template_specs() -> Vec<VideoTemplate> {
    builtin_video_template_specs_with_beta(is_beta_enabled())
}

pub fn lookup_video_template(id: &str, include_beta: bool) -> TemplateLookup {
    let norm = normalize_template_id(id);
    if is_retired_video_template_id(&norm) {
        return TemplateLookup::Retired {
            normalized_id: norm,
        };
    }
    if let Some(tpl) = builtin_video_template_specs_with_beta(include_beta)
        .into_iter()
        .find(|t| t.id == norm)
        .or_else(|| legacy_specs(false).into_iter().find(|t| t.id == norm))
    {
        TemplateLookup::Active(tpl)
    } else {
        TemplateLookup::Unknown
    }
}

pub fn find_video_template(id: &str) -> Option<VideoTemplate> {
    match lookup_video_template(id, is_beta_enabled()) {
        TemplateLookup::Active(t) => Some(t),
        _ => None,
    }
}

pub fn summarize_video_template(t: &VideoTemplate) -> VideoTemplateSummary {
    let roles: Vec<&str> = t.required_roles.iter().map(|r| r.title.as_str()).collect();
    VideoTemplateSummary {
        id: t.id.clone(),
        name: t.name.clone(),
        tagline: t.tagline.clone(),
        description: t.description.clone(),
        category: t.category,
        slot_kind: t.slot_kind,
        aspect_scope: t.aspect_scope,
        is_legacy: t.is_legacy,
        is_custom: t.is_custom,
        aspect_label: match t.aspect_scope {
            AspectRatioScope::Portrait9x16Only => "9:16".into(),
            AspectRatioScope::Landscape16x9Only => "16:9".into(),
            AspectRatioScope::Any => match t.canvas {
                ProjectCanvas::Vertical9x16 => "9:16".into(),
                _ => "16:9".into(),
            },
        },
        accent_hex: t.accent_hex.clone(),
        badge: t.badge.clone(),
        filter_name: t.filter_name.clone(),
        transition_name: t.transition_name.clone(),
        music_title: t.music_title.clone(),
        caption_summary: t.caption_summary.clone(),
        zoom_summary: t.zoom_summary.clone(),
        recipe_version: t.recipe_version.clone(),
        is_beta: t.is_beta,
        editable_controls_csv: t.editable_controls.join(","),
        required_roles_summary: roles.join(" → "),
    }
}

/// UniFFI-exported summary catalog for Studio's left Templates drawer.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn builtin_video_templates() -> Vec<VideoTemplateSummary> {
    builtin_video_template_specs()
        .iter()
        .map(summarize_video_template)
        .collect()
}

pub fn builtin_video_templates_with_beta(include_beta: bool) -> Vec<VideoTemplateSummary> {
    builtin_video_template_specs_with_beta(include_beta)
        .iter()
        .map(summarize_video_template)
        .collect()
}

fn resolve_audio_cache_dir(ctx: &ToolContext<'_>) -> PathBuf {
    if let Some(root) = ctx.cache_root {
        return root.to_path_buf();
    }
    if let Some(default_root) = crate::tools::default_cache_root() {
        return default_root;
    }
    std::env::temp_dir().join("ugli-audio-library")
}

fn clean_recipe_owned_layers(working: &mut Document, prev: &AppliedTemplateRecord) {
    clean_recipe_owned_layers_inner(working, prev, false);
}

fn clean_recipe_owned_layers_inner(
    working: &mut Document,
    prev: &AppliedTemplateRecord,
    ignore_manual_overrides: bool,
) {
    // Only strip items explicitly owned by this recipe instance (respecting manual overrides on
    // in-place revisions, or stripping all prior recipe-owned layers when branching a fresh template).
    // Never touch unrelated user-authored layers, manual audio, masks, or edits from legacy projects!
    let overridden: BTreeSet<&str> = if ignore_manual_overrides {
        BTreeSet::new()
    } else {
        prev.manual_overrides.keys().map(String::as_str).collect()
    };

    if ignore_manual_overrides && !prev.generated_instance_ids.is_empty() {
        let ids: BTreeSet<&str> = prev
            .generated_instance_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .sequence_instances
            .retain(|inst| !ids.contains(inst.id.as_str()));
    }
    if !prev.generated_audio_clip_ids.is_empty() {
        let ids: BTreeSet<&str> = prev
            .generated_audio_clip_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .audio_clips
            .retain(|c| !ids.contains(c.id.as_str()));
    }
    if !prev.generated_text_ids.is_empty() {
        let ids: BTreeSet<&str> = prev
            .generated_text_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .timed_texts
            .retain(|t| !ids.contains(t.id.as_str()));
    }
    if !prev.generated_zoom_ids.is_empty() {
        let ids: BTreeSet<&str> = prev
            .generated_zoom_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .zoom_sections
            .retain(|z| !ids.contains(z.id.as_str()));
    }
    working.project.media_overlays.retain(|o| {
        !prev.generated_overlay_ids.contains(&o.id) || overridden.contains(o.id.as_str())
    });
    if !prev.generated_animation_scopes.is_empty() {
        let scopes: BTreeSet<ClipScope> = prev.generated_animation_scopes.iter().copied().collect();
        working
            .project
            .animations
            .retain(|a| !scopes.contains(&a.scope));
    }
    if !prev.generated_grade_source_ids.is_empty() {
        let sids: BTreeSet<&str> = prev
            .generated_grade_source_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .color_grades
            .retain(|g| !sids.contains(g.source_id.as_str()));
    }
    if !prev.generated_transition_ids.is_empty() {
        let tids: BTreeSet<&str> = prev
            .generated_transition_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .transitions
            .retain(|t| !tids.contains(t.id.as_str()));
    }
}

/// Deterministically strip all layers generated by prior templates/blocks on `working` before
/// compiling a new template onto a branched child version (preserving any unrelated user layers).
pub(crate) fn strip_all_prior_template_layers(working: &mut Document) {
    if let Some(prev) = working.project.applied_template.clone() {
        clean_recipe_owned_layers_inner(working, &prev, true);
    }
    let blocks = std::mem::take(&mut working.project.applied_templates);
    for block in &blocks {
        clean_block_owned_layers_inner(working, block, true);
    }
    working.project.applied_template = None;
    working.project.applied_templates.clear();
}

/// Prune any orphaned transitions whose `left_instance_id` or `right_instance_id` no longer exist
/// as adjacent clip instances in `sequence_instances` (or whose `seam_index` exceeds active seams).
fn prune_orphaned_transitions(working: &mut Document) {
    if !working.project.sequence_instances.is_empty() {
        let positions: HashMap<String, usize> = working
            .project
            .sequence_instances
            .iter()
            .enumerate()
            .map(|(idx, inst)| (inst.id.clone(), idx))
            .collect();
        let max_seams = working.project.sequence_instances.len().saturating_sub(1);
        working.project.transitions.retain_mut(|t| {
            match (
                t.left_instance_id.as_deref(),
                t.right_instance_id.as_deref(),
            ) {
                (Some(left), Some(right)) => {
                    if let (Some(&li), Some(&ri)) = (positions.get(left), positions.get(right))
                        && li + 1 == ri
                    {
                        t.seam_index = li as u32;
                        true
                    } else {
                        false
                    }
                }
                (Some(_), None) | (None, Some(_)) => false,
                (None, None) => (t.seam_index as usize) < max_seams,
            }
        });
    } else {
        // Without sequence instances, any transition pinned to a deleted instance ID is orphaned.
        working
            .project
            .transitions
            .retain(|t| t.left_instance_id.is_none() && t.right_instance_id.is_none());
    }
}

/// Remove any existing template-generated Music bed on A2 before inserting a new template Music bed
/// so sequential/composed template applies never stack duplicate template music tracks.
/// Unrelated user-added manual music clips are preserved.
fn strip_prior_template_music_clips(working: &mut Document) {
    let mut template_audio_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(ref rec) = working.project.applied_template {
        template_audio_ids.extend(rec.generated_audio_clip_ids.iter().cloned());
    }
    for block in &working.project.applied_templates {
        template_audio_ids.extend(block.generated_audio_clip_ids.iter().cloned());
    }
    if template_audio_ids.is_empty() {
        return;
    }
    let removed_music_ids: BTreeSet<String> = working
        .project
        .audio_clips
        .iter()
        .filter(|c| c.kind == AudioClipKind::Music && template_audio_ids.contains(&c.id))
        .map(|c| c.id.clone())
        .collect();
    if removed_music_ids.is_empty() {
        return;
    }
    working
        .project
        .audio_clips
        .retain(|c| !removed_music_ids.contains(&c.id));
    if let Some(ref mut rec) = working.project.applied_template {
        rec.generated_audio_clip_ids
            .retain(|id| !removed_music_ids.contains(id));
    }
    for block in &mut working.project.applied_templates {
        block
            .generated_audio_clip_ids
            .retain(|id| !removed_music_ids.contains(id));
    }
}

fn premise_text_style() -> TimedTextStyle {
    TimedTextStyle {
        family: TextFamily::Sans,
        weight: 700,
        size: 56.0,
        foreground_rgb: 0xFFFFFF,
        alignment: TextAlignment::Center,
        background_opacity: 0.82,
        background_rgb: 0x0E1014,
        stroke_rgb: None,
        stroke_width: 0.0,
        shadow_opacity: 0.45,
        uppercase: false,
        letter_spacing: 0.2,
        corner_radius: 12.0,
        ..TimedTextStyle::default()
    }
}

fn badge_label_style() -> TimedTextStyle {
    TimedTextStyle {
        family: TextFamily::Sans,
        weight: 700,
        size: 46.0,
        foreground_rgb: 0xFBE8C2,
        alignment: TextAlignment::Center,
        background_opacity: 0.84,
        background_rgb: 0x12141A,
        stroke_rgb: Some(0xFF5500),
        stroke_width: 1.5,
        shadow_opacity: 0.40,
        uppercase: false,
        letter_spacing: 0.4,
        corner_radius: 10.0,
        ..TimedTextStyle::default()
    }
}

/// Compile and atomically apply a validated `ResolvedTemplatePlan` to `doc` inside an isolated
/// child sequence version (T2, T3, T4, T5, T6, T8).
///
/// Any validation error aborts on the cloned working document, leaving `doc` 100% untouched.
pub fn apply_resolved_plan_to_document(
    doc: &mut Document,
    plan: &ResolvedTemplatePlan,
    ctx: &ToolContext<'_>,
    create_child_version: bool,
) -> Result<TemplateExecutionReceipt, String> {
    let allow_beta = plan.template_id == BETA_VIDEO_TEMPLATE_ID || is_beta_enabled();
    let template = match lookup_video_template(&plan.template_id, allow_beta) {
        TemplateLookup::Active(t) => t,
        TemplateLookup::Retired { normalized_id } => {
            return Err(retired_template_message(&normalized_id));
        }
        TemplateLookup::Unknown => {
            return Err(format!("Unknown video template `{}`.", plan.template_id));
        }
    };

    validate_plan_for_document(plan, doc)?;
    if !is_template_allowed_for_project(&template, &doc.project) {
        return Err(canvas_mismatch_message(&template, &doc.project));
    }

    // Route declarative / composable blocks through the declarative compiler while keeping
    // the exact same child-version isolation and TemplateExecutionReceipt contract.
    if template.declarative.is_some() {
        return apply_declarative_plan_to_document(doc, &template, plan, ctx, create_child_version);
    }

    let mut working = doc.clone();

    // 1. Child version isolation (T2): snapshot parent & branch cleanly from the nearest
    // non-template ancestor (or explicit `baseVersionId`) before recipe compilation.
    let (parent_version_id, child_version_id) = if create_child_version {
        let child_name = format!("{} ({})", template.name, plan.mode.replace('_', " "));
        let (p_id, c_id) = versions::begin_recipe_child_version_from(
            &mut working,
            child_name,
            template.canvas,
            plan.base_version_id.as_deref(),
        )?;
        // Deterministically strip any template-generated layers if the chosen base had prior
        // template metadata (e.g. explicit `baseVersionId` pointing to a template child).
        strip_all_prior_template_layers(&mut working);
        (Some(p_id), Some(c_id))
    } else {
        let prev = working.project.applied_template.clone();
        let p_id = prev.as_ref().and_then(|r| r.parent_version_id.clone());
        let c_id = working.project.active_version_id.clone();
        if let Some(ref prev_rec) = prev
            && prev_rec.template_id == template.id
            && prev_rec.recipe_version.is_some()
        {
            clean_recipe_owned_layers(&mut working, prev_rec);
        }
        working.project.canvas = template.canvas;
        (p_id, c_id)
    };

    // 2. Build occurrence-aware SequenceInstances (T4) without copying media or changing source order
    let mut instances = Vec::with_capacity(plan.slots.len());
    let mut generated_instance_ids = Vec::with_capacity(plan.slots.len());
    let mut receipt_slots = Vec::with_capacity(plan.slots.len());

    let mut edited_cursor = 0_i64;
    for slot in &plan.slots {
        let sid_uuid = uuid::Uuid::parse_str(&slot.source_id)
            .map_err(|_| format!("Invalid source UUID `{}` in plan.", slot.source_id))?;
        let sid = SourceId::try_from(sid_uuid)
            .map_err(|_| format!("Expected UUIDv7 source ID `{}`.", slot.source_id))?;
        instances.push(SequenceInstance {
            id: slot.instance_id.clone(),
            source_id: sid,
            start_flicks: slot.start_flicks,
            end_flicks: slot.end_flicks,
            role: Some(slot.role.clone()),
            label: slot.label.clone(),
        });
        generated_instance_ids.push(slot.instance_id.clone());
        let dur = slot.end_flicks - slot.start_flicks;
        receipt_slots.push(ReceiptSlotSpan {
            instance_id: slot.instance_id.clone(),
            role: slot.role.clone(),
            source_id: slot.source_id.clone(),
            source_start_flicks: slot.start_flicks,
            source_end_flicks: slot.end_flicks,
            edited_start_flicks: edited_cursor,
            edited_end_flicks: edited_cursor + dur,
            label: slot.label.clone(),
        });
        edited_cursor += dur;
    }
    working.project.sequence_instances = instances;
    prune_orphaned_transitions(&mut working);
    let edited_duration_flicks = edited_cursor.max(FLICKS_PER_SECOND / 2);

    // 3. Framing: preserve readable screen/UI controls for `show_result_first` (Fit on landscape
    // screen demos unless portrait; Fill on portrait sources) and neutral framing for others.
    let source_ids_and_dims: Vec<(SourceId, u32, u32)> = working
        .project
        .sources()
        .iter()
        .map(|s| (s.id, s.display_width, s.display_height))
        .collect();
    for (sid, w, h) in source_ids_and_dims {
        let mut framing = working
            .project
            .sources()
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.framing.clone())
            .unwrap_or_default();
        framing.mode = if template.id == "show_result_first" && w > h {
            // Keep screen controls and outcome state readable inside 9:16
            FramingMode::Fit
        } else if template.id == "before_after" && plan.mode == "sequential_fallback" {
            FramingMode::Fit
        } else {
            FramingMode::Fill
        };
        let _ = working.project.set_source_framing(sid, framing);
    }

    // 4. Captions: keep pinned premise separate from transcript captions; enable captions on spoken
    // takes when transcript words exist (honoring existing user corrections!).
    let has_words = !working.words.is_empty();
    let enable_captions = match template.id.as_str() {
        "one_line_one_moment" => plan.mode == "spoken" && has_words,
        "show_result_first" => has_words,
        _ => false,
    };
    working.captions.enabled = enable_captions;
    if enable_captions {
        working.captions.rules = captions::Rules {
            max_chars_per_line: 18,
            max_lines: 2,
            min_sec: 0.55,
            max_sec: 3.0,
            max_cps: 20.0,
        };
        working.captions.style = captions::Style {
            preset: "bold".into(),
            size: "medium".into(),
            background: "shadow".into(),
            position: "bottom".into(),
            color: "white".into(),
            avoid_bubble: true,
            ..Default::default()
        };
        working.captions.visuals.style = Some(Appearance {
            preset: "bold".into(),
            font: "Inter".into(),
            weight: 800,
            size: 64,
            color: "#FFFFFF".into(),
            background: "box".into(),
            position: Position { x: 0.5, y: 0.74 },
            highlight: true,
            highlight_color: "#FF5500".into(),
            avoid_bubble: true,
        });
    }

    // 5. Color grading: neutral by default to preserve skin & true visual evidence;
    // light consistent grade only for `month_in_moments` when colors allow.
    let mut generated_grade_source_ids = Vec::new();
    let mut filter_preset_id = "neutral".to_string();
    if template.id == BETA_VIDEO_TEMPLATE_ID
        && let Some(preset) = find_filter_preset("clean_studio")
    {
        filter_preset_id = preset.id.clone();
        let sids: Vec<String> = working
            .project
            .sources()
            .iter()
            .map(|s| s.id.as_uuid().to_string())
            .collect();
        for sid in sids {
            // Only add if user hasn't already graded this source
            if !working
                .project
                .color_grades
                .iter()
                .any(|g| g.source_id == sid)
            {
                let mut g = preset.to_color_grade(sid.clone(), 0.35);
                g.scope = ColorGradeScope::AllTracks;
                working.project.color_grades.push(g);
                generated_grade_source_ids.push(sid);
            }
        }
    }

    // 6. Instance-scoped TimedText labels (pinned premise / opener / Before & After / dates)
    // Using `instance_id: Some(slot.instance_id)` ensures opener A's label NEVER leaks onto E!
    let mut generated_text_ids = Vec::new();
    let mut generated_layer_ids = Vec::new();
    let mut hook_text = String::new();
    let mut hook_text_id = None;

    let mut generated_overlay_ids = Vec::new();
    let mut billboard_layers = BTreeMap::new();
    for (idx, slot) in plan.slots.iter().enumerate() {
        if super::reel_styles::is_clip_style(&template.id) {
            use super::overlay::{MediaOverlay, OverlayKind};
            billboard_layers.insert(
                slot.instance_id.clone(),
                super::reel_styles::billboard_scene(&working, slot),
            );
            let file = super::reel_styles::render_shot(
                &working,
                billboard_layers.get(&slot.instance_id),
                &template.id,
                slot,
                idx,
                idx + 1 == plan.slots.len(),
                ctx,
                true,
            )?;
            let id = Uuid::now_v7().to_string();
            working.project.media_overlays.push(MediaOverlay {
                instance_id: Some(slot.instance_id.clone()),
                id: id.clone(),
                source_id: slot.source_id.clone(),
                asset_path: file.to_string_lossy().into_owned(),
                kind: OverlayKind::Cutaway,
                start_flicks: slot.start_flicks,
                end_flicks: slot.end_flicks,
                track_index: 0,
                source_offset_flicks: 0,
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                corner_radius: 0.0,
                shadow_opacity: 0.0,
                opacity: 1.0,
                fade_ms: 0,
                mute_overlay_audio: true,
                cutaway_mode: crate::model::overlay::CutawayMode::Overlay,
                frame_style: crate::model::overlay::OverlayFrameStyle::None,
                ken_burns: None,
                behind_subject: false,
                graphic_asset_id: None,
                anchor: crate::model::overlay::GraphicAnchor::default(),
                scale: 1.0,
                rotation_deg: 0.0,
                source_in_ms: 0,
                source_out_ms: None,
                z_index: 0,
            });
            generated_overlay_ids.push(id.clone());
            generated_layer_ids.push(id);
            continue;
        }
        let Some(ref label) = slot.label else {
            continue;
        };
        if label.trim().is_empty() {
            continue;
        }
        let tid = Uuid::now_v7().to_string();
        let (x, y, width, style) = match template.id.as_str() {
            "one_line_one_moment" => (0.08, 0.14, 0.84, premise_text_style()),
            "show_result_first" => (0.10, 0.12, 0.80, badge_label_style()),
            "before_after" => (0.22, 0.12, 0.56, badge_label_style()),
            _ => (0.14, 0.12, 0.72, badge_label_style()),
        };
        // Full premise on frame 0 through the slot for one_line_one_moment & opener A
        let text_item = TimedText {
            id: tid.clone(),
            source_id: slot.source_id.clone(),
            start_flicks: slot.start_flicks,
            end_flicks: slot.end_flicks,
            text: label.clone(),
            x,
            y,
            width,
            style,
            instance_id: Some(slot.instance_id.clone()),
            label: None,
            behind_subject: false,
            ..TimedText::default()
        };
        working.project.timed_texts.push(text_item);
        generated_text_ids.push(tid.clone());
        generated_layer_ids.push(tid.clone());
        if idx == 0 {
            hook_text = label.clone();
            hook_text_id = Some(tid);
        }
    }

    // 7. A2 Audio: optional bed (mutable!) + transient-aligned contact accent SFX (T6)
    let cache_dir = resolve_audio_cache_dir(ctx);
    let library = builtin_audio_library();
    let mut generated_audio_clip_ids = Vec::new();
    let mut music_clip_added = false;
    let mut sfx_clips_added = 0usize;

    if !plan.audio_policy.muted
        && let Some(ref music_id) = plan.audio_policy.music_library_id
        && let Some(track) = library.iter().find(|t| t.id == *music_id)
    {
        strip_prior_template_music_clips(&mut working);
        let wav_path = ensure_library_wav(music_id, &cache_dir)
            .map_err(|e| format!("Could not materialize audio bed `{music_id}`: {e}"))?;
        let cid = Uuid::now_v7().to_string();
        working.project.audio_clips.push(AudioTrackClip {
            id: cid.clone(),
            library_id: Some(music_id.clone()),
            asset_path: wav_path.to_string_lossy().into_owned(),
            title: track.title.clone(),
            kind: AudioClipKind::Music,
            start_flicks: 0,
            end_flicks: edited_duration_flicks,
            source_offset_flicks: 0,
            gain_db: plan.audio_policy.music_gain_db,
            ducking_db: plan.audio_policy.music_ducking_db,
            fade_in_ms: 250,
            fade_out_ms: 600,
            loop_to_fit: true,
            muted: false,
            anchor: None,
            label: None,
            end_mode: Default::default(),
            ..Default::default()
        });
        generated_audio_clip_ids.push(cid.clone());
        generated_layer_ids.push(cid);
        music_clip_added = true;
    }

    for (instance_id, sfx_id, at_flicks) in super::reel_styles::sound_cues(plan) {
        let track = library
            .iter()
            .find(|t| t.id == sfx_id)
            .ok_or_else(|| format!("Unknown accent {sfx_id}"))?;
        let wav_path = ensure_library_wav(sfx_id, &cache_dir)
            .map_err(|e| format!("Could not materialize contact accent `{sfx_id}`: {e}"))?;
        let cid = Uuid::now_v7().to_string();
        if let Some(scene) = instance_id.and_then(|id| billboard_layers.get_mut(id)) {
            scene.sound_clip_id = Some(cid.clone());
        }
        let dur_flicks = (i64::from(track.duration_ms.max(150)) * FLICKS_PER_SECOND) / 1000;
        let start = at_flicks.max(0);
        working.project.audio_clips.push(AudioTrackClip {
            id: cid.clone(),
            library_id: Some(sfx_id.to_string()),
            asset_path: wav_path.to_string_lossy().into_owned(),
            title: track.title.clone(),
            kind: AudioClipKind::Sfx,
            start_flicks: start,
            end_flicks: start + dur_flicks,
            source_offset_flicks: 0,
            gain_db: -8.0,
            ducking_db: 0.0,
            fade_in_ms: 10,
            fade_out_ms: 40,
            loop_to_fit: false,
            muted: false,
            anchor: None,
            label: None,
            end_mode: Default::default(),
            ..Default::default()
        });
        generated_audio_clip_ids.push(cid.clone());
        generated_layer_ids.push(cid);
        sfx_clips_added += 1;
    }

    // 8. Voice polish: gentle speech clarity when voice is present
    let voice_polish_enabled = has_words && !super::reel_styles::is_clip_style(&template.id);
    if voice_polish_enabled {
        working.project.voice_polish = VoicePolishSettings {
            enabled: true,
            noise_reduction: 0.30,
            voice_isolation: false,
            target_lufs: -14.0,
            true_peak_dbtp: -1.0,
            ..Default::default()
        };
    }

    // 9. Persist AppliedTemplateRecord + mirrored AppliedTemplateBlock with ownership & sync active version slot atomically
    let legacy_block = AppliedTemplateBlock {
        block_id: Uuid::now_v7().to_string(),
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        slot_kind: template.slot_kind,
        placement: TemplatePlacement::ReplaceTimeline,
        applied_at: Utc::now().to_rfc3339(),
        recipe_version: template.recipe_version.clone(),
        plan_id: Some(plan.plan_id.clone()),
        start_edited_flicks: 0,
        end_edited_flicks: edited_duration_flicks,
        generated_instance_ids: generated_instance_ids.clone(),
        generated_audio_clip_ids: generated_audio_clip_ids.clone(),
        generated_text_ids: generated_text_ids.clone(),
        generated_zoom_ids: vec![],
        generated_animation_scopes: vec![],
        generated_overlay_ids: generated_overlay_ids.clone(),
        generated_grade_source_ids: generated_grade_source_ids.clone(),
        generated_transition_ids: vec![],
        manual_overrides: BTreeMap::new(),
    };
    working.project.applied_templates = vec![legacy_block];
    working.project.applied_template = Some(AppliedTemplateRecord {
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        applied_at: Utc::now().to_rfc3339(),
        recipe_version: Some(template.recipe_version.clone()),
        plan_id: Some(plan.plan_id.clone()),
        parent_version_id: parent_version_id.clone(),
        child_version_id: child_version_id.clone(),
        mode: Some(plan.mode.clone()),
        generated_instance_ids,
        billboard_layers,
        generated_audio_clip_ids,
        generated_overlay_ids,
        generated_text_ids,
        generated_zoom_ids: vec![],
        generated_animation_scopes: vec![],
        generated_grade_source_ids: generated_grade_source_ids.clone(),
        generated_transition_ids: vec![],
        manual_overrides: BTreeMap::new(),
    });
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);

    working.validate().map_err(|e| {
        format!(
            "Reel recipe `{}` failed document validation: {e}",
            template.id
        )
    })?;

    *doc = working;

    Ok(TemplateExecutionReceipt {
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        plan_id: plan.plan_id.clone(),
        mode: plan.mode.clone(),
        canvas: template.canvas,
        parent_version_id,
        child_version_id,
        pacing_cuts_added: 0,
        captions_enabled: enable_captions,
        filter_preset_id,
        graded_sources: generated_grade_source_ids.len(),
        transition_kind: None,
        transitions_applied: 0,
        music_clip_added,
        music_muted: plan.audio_policy.muted,
        sfx_clips_added,
        hook_text,
        hook_text_id,
        motion_animation_added: false,
        zooms_added: 0,
        voice_polish_enabled,
        slots: receipt_slots,
        generated_layer_ids,
        warnings: plan.warnings.clone(),
        fit_reason: plan.fit_reason.clone(),
        agent_follow_up_prompt: template.agent_creative_directives.clone(),
    })
}

/// Convenience one-step plan + apply helper (used by one-click Studio Apply and direct MCP apply).
pub fn apply_video_template_to_document(
    doc: &mut Document,
    template_id: &str,
    ctx: &ToolContext<'_>,
    options: &PlanRequestOptions,
    base_revision: u64,
    create_child_version: bool,
) -> Result<TemplateExecutionReceipt, PlanApplyError> {
    let plan = plan_reel_recipe(doc, base_revision, template_id, options, ctx)
        .map_err(PlanApplyError::Lookup)?;
    apply_resolved_plan_to_document(doc, &plan, ctx, create_child_version)
        .map_err(PlanApplyError::Apply)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanApplyError {
    Lookup(PlanLookupError),
    Apply(String),
}

/// Revision actions supported on an active Reel recipe child without recreating from scratch (T7).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateRevisionRequest {
    /// Replace a slot (`instanceId` or `role`, e.g. `"opening_proof"`) with a new source range.
    #[serde(default)]
    pub replace_slot: Option<SlotReplacement>,
    #[serde(default)]
    pub billboard_layer: Option<super::billboard::LayerEdit>,
    /// Mute or unmute recipe-generated background music bed.
    #[serde(default)]
    pub mute_music: Option<bool>,
    /// Update the premise / opener timed-text copy.
    #[serde(default)]
    pub premise_line: Option<String>,
    /// Trim a specific instance's start/end in flicks (e.g. trim A by 3 frames, leaving E intact!).
    #[serde(default)]
    pub trim_instance: Option<InstanceTrim>,
    /// Remove a moment by `instanceId` (e.g. `month_in_moments`).
    #[serde(default)]
    pub remove_instance_id: Option<String>,
    /// Explicit instance order (`Vec<instanceId>`) for manual reordering.
    #[serde(default)]
    pub reorder_instance_ids: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotReplacement {
    /// Target `instanceId` or `role` (e.g. `"inst-a"` or `"opening_proof"`).
    pub target: String,
    #[serde(default)]
    pub source_id: Option<String>,
    pub start_flicks: i64,
    pub end_flicks: i64,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceTrim {
    pub instance_id: String,
    #[serde(default)]
    pub start_delta_flicks: i64,
    #[serde(default)]
    pub end_delta_flicks: i64,
}

fn occurrence_slot(inst: &SequenceInstance) -> PlannedSlot {
    PlannedSlot {
        caption: None,
        cue: None,
        instance_id: inst.id.clone(),
        source_id: inst.source_id.as_uuid().to_string(),
        role: inst.role.clone().unwrap_or_default(),
        label: inst.label.clone(),
        start_flicks: inst.start_flicks,
        end_flicks: inst.end_flicks,
        edited_start_flicks: 0,
        edited_end_flicks: inst.duration_flicks(),
        reason: String::new(),
        evidence: Default::default(),
        alternatives: vec![],
    }
}

/// Apply targeted creator revisions (replace opener, mute music, edit premise line, trim instance,
/// remove/reorder moment) directly on the active recipe child while preserving unrelated edits.
pub fn revise_applied_template_on_document(
    doc: &mut Document,
    req: &TemplateRevisionRequest,
    ctx: &ToolContext<'_>,
) -> Result<TemplateExecutionReceipt, String> {
    let mut working = doc.clone();
    let Some(mut record) = working.project.applied_template.clone() else {
        return Err("No active Reel recipe on this sequence version to revise.".into());
    };
    if is_retired_video_template_id(&record.template_id) {
        return Err(retired_template_message(&normalize_template_id(
            &record.template_id,
        )));
    }

    let mut warnings = Vec::new();

    if let Some(edit) = &req.billboard_layer
        && (!super::reel_styles::is_clip_style(&record.template_id)
            || (record.template_id != "billboard" && edit.changes_artwork())
            || !record.generated_instance_ids.contains(&edit.instance_id)
            || !working
                .project
                .sequence_instances
                .iter()
                .any(|i| i.id == edit.instance_id))
    {
        return Err("Choose a text property supported by the selected template phrase.".into());
    }
    // 1. Replace a slot (e.g. replace opening proof shot)
    if let Some(ref rep) = req.replace_slot {
        let Some(pos) = working.project.sequence_instances.iter().position(|inst| {
            inst.id == rep.target || inst.role.as_deref() == Some(rep.target.as_str())
        }) else {
            return Err(format!("No sequence slot matches `{}`.", rep.target));
        };
        let target_sid = if let Some(ref new_sid) = rep.source_id {
            uuid::Uuid::parse_str(new_sid)
                .ok()
                .and_then(|u| SourceId::try_from(u).ok())
                .ok_or_else(|| format!("Invalid replacement sourceId `{new_sid}`."))?
        } else {
            working.project.sequence_instances[pos].source_id
        };
        let source_dur = working
            .project
            .sources()
            .iter()
            .find(|s| s.id == target_sid)
            .map(|s| s.duration.0)
            .ok_or_else(|| "Replacement source does not exist in project.".to_string())?;
        if rep.start_flicks < 0 || rep.end_flicks <= rep.start_flicks || rep.end_flicks > source_dur
        {
            return Err("Replacement slot range is outside source bounds.".into());
        }
        let inst = &mut working.project.sequence_instances[pos];
        inst.source_id = target_sid;
        inst.start_flicks = rep.start_flicks;
        inst.end_flicks = rep.end_flicks;
        if let Some(ref lbl) = rep.label {
            inst.label = Some(lbl.clone());
        }
        let inst_id = inst.id.clone();
        let new_src_str = target_sid.as_uuid().to_string();
        // Keep instance-scoped TimedText overlays attached to that slot aligned to the new range
        for text in &mut working.project.timed_texts {
            if text.instance_id.as_deref() == Some(inst_id.as_str()) {
                text.source_id = new_src_str.clone();
                text.start_flicks = rep.start_flicks;
                text.end_flicks = rep.end_flicks;
                if let Some(ref lbl) = rep.label {
                    text.text = lbl.clone();
                }
            }
        }
        record.manual_overrides.insert(
            format!("slot:{inst_id}"),
            format!("{}:{}..{}", new_src_str, rep.start_flicks, rep.end_flicks),
        );
    }

    // 2. Trim a specific instance without touching any other occurrence of the same source!
    if let Some(ref tr) = req.trim_instance {
        let Some(pos) = working
            .project
            .sequence_instances
            .iter()
            .position(|inst| inst.id == tr.instance_id)
        else {
            return Err(format!("Unknown sequence instance `{}`.", tr.instance_id));
        };
        let sid = working.project.sequence_instances[pos].source_id;
        let source_dur = working
            .project
            .sources()
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.duration.0)
            .ok_or_else(|| "Source missing.".to_string())?;
        working.project.sequence_instances[pos]
            .trim(tr.start_delta_flicks, tr.end_delta_flicks, source_dur)
            .map_err(|e| e.to_string())?;
        let new_s = working.project.sequence_instances[pos].start_flicks;
        let new_e = working.project.sequence_instances[pos].end_flicks;
        for text in &mut working.project.timed_texts {
            if text.instance_id.as_deref() == Some(tr.instance_id.as_str()) {
                text.start_flicks = new_s;
                text.end_flicks = new_e;
            }
        }
        record.manual_overrides.insert(
            format!("trim:{}", tr.instance_id),
            format!("{new_s}..{new_e}"),
        );
    }

    // 3. Remove a moment instance (recomputing transition seams cleanly)
    if let Some(ref rem_id) = req.remove_instance_id {
        let before = working.project.sequence_instances.len();
        working
            .project
            .sequence_instances
            .retain(|i| i.id != *rem_id);
        if working.project.sequence_instances.len() == before {
            return Err(format!("Unknown sequence instance `{rem_id}`."));
        }
        if working.project.sequence_instances.is_empty() {
            return Err("Cannot remove the final remaining shot from a sequence.".into());
        }
        working
            .project
            .timed_texts
            .retain(|t| t.instance_id.as_deref() != Some(rem_id.as_str()));
        super::sequence::recompute_instance_transition_seams(
            &mut working.project.transitions,
            &working.project.sequence_instances,
        );
    }

    // 4. Manual instance reorder (recomputing derived seam indices)
    if let Some(ref order) = req.reorder_instance_ids {
        let mut by_id: HashMap<String, SequenceInstance> = working
            .project
            .sequence_instances
            .drain(..)
            .map(|i| (i.id.clone(), i))
            .collect();
        if order.len() != by_id.len() {
            return Err("reorderInstanceIds must list every current instance exactly once.".into());
        }
        let mut reordered = Vec::with_capacity(order.len());
        for id in order {
            let Some(inst) = by_id.remove(id) else {
                return Err(format!(
                    "Unknown or duplicate instance `{id}` in reorder list."
                ));
            };
            reordered.push(inst);
        }
        working.project.sequence_instances = reordered;
        super::sequence::recompute_instance_transition_seams(
            &mut working.project.transitions,
            &working.project.sequence_instances,
        );
    }

    // 5. Update premise / opener copy
    if let Some(ref line) = req.premise_line {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err("premiseLine cannot be empty.".into());
        }
        if super::reel_styles::is_clip_style(&record.template_id)
            && let Some(first) = working.project.sequence_instances.first_mut()
        {
            first.label = Some(trimmed.chars().take(48).collect());
        } else if let Some(tid) = record.generated_text_ids.first()
            && let Some(text) = working
                .project
                .timed_texts
                .iter_mut()
                .find(|t| t.id == *tid)
        {
            text.text = trimmed.to_string();
            record
                .manual_overrides
                .insert(tid.clone(), trimmed.to_string());
        } else {
            warnings.push("No recipe-owned title existed to update.".into());
        }
    }

    // 6. Mute / unmute recipe-generated music bed (preserving unrelated manual audio!)
    let music_muted: bool;
    if let Some(mute) = req.mute_music {
        music_muted = mute;
        let owned_audio: BTreeSet<&str> = record
            .generated_audio_clip_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut found_music = false;
        for clip in &mut working.project.audio_clips {
            if owned_audio.contains(clip.id.as_str()) && clip.kind == AudioClipKind::Music {
                clip.muted = mute;
                found_music = true;
            }
        }
        if !mute && !found_music {
            // Re-add optional ambient pulse bed if creator unmutes a voice-only draft
            let cache_dir = resolve_audio_cache_dir(ctx);
            let total_flicks: i64 = working
                .project
                .sequence_instances
                .iter()
                .map(SequenceInstance::duration_flicks)
                .sum::<i64>()
                .max(sec_to_flicks(1.0));
            let bed = if super::reel_styles::is_clip_style(&record.template_id) {
                super::reel_styles::music_bed(&record.template_id)
            } else {
                "ambient_pulse"
            };
            if let Ok(wav_path) = ensure_library_wav(bed, &cache_dir) {
                let cid = Uuid::now_v7().to_string();
                working.project.audio_clips.push(AudioTrackClip {
                    id: cid.clone(),
                    library_id: Some(bed.into()),
                    asset_path: wav_path.to_string_lossy().into_owned(),
                    title: "Ambient Pulse".into(),
                    kind: AudioClipKind::Music,
                    start_flicks: 0,
                    end_flicks: total_flicks,
                    source_offset_flicks: 0,
                    gain_db: -21.0,
                    ducking_db: -12.0,
                    fade_in_ms: 250,
                    fade_out_ms: 600,
                    loop_to_fit: true,
                    muted: false,
                    anchor: None,
                    label: None,
                    end_mode: Default::default(),
                    ..Default::default()
                });
                record.generated_audio_clip_ids.push(cid);
            }
        }
        record
            .manual_overrides
            .insert("music_muted".into(), mute.to_string());
    } else {
        music_muted = !working
            .project
            .audio_clips
            .iter()
            .any(|c| c.kind == AudioClipKind::Music && !c.muted);
    }

    if super::reel_styles::is_clip_style(&record.template_id)
        && (req.billboard_layer.is_some()
            || req.replace_slot.is_some()
            || req.trim_instance.is_some()
            || req.premise_line.is_some()
            || req.reorder_instance_ids.is_some()
            || req.remove_instance_id.is_some())
    {
        let instances = working.project.sequence_instances.clone();
        working.project.media_overlays.retain(|o| {
            !record.generated_overlay_ids.contains(&o.id)
                || instances
                    .iter()
                    .any(|inst| Some(&inst.id) == o.instance_id.as_ref())
        });
        // Preserve user-adjusted cue offsets when a phrase moves or is removed.
        {
            let starts = |sequence: &[SequenceInstance]| {
                let mut cursor = 0;
                sequence
                    .iter()
                    .map(|inst| {
                        let start = cursor;
                        cursor += inst.duration_flicks();
                        (inst.id.clone(), start)
                    })
                    .collect::<BTreeMap<_, _>>()
            };
            let before = starts(&doc.project.sequence_instances);
            let after = starts(&instances);
            // Older portrait edits saved generated A2 clips without their phrase ID. Recover
            // an unambiguous owner on the original clock, before any reorder or deletion.
            let linked: BTreeSet<_> = record
                .billboard_layers
                .values()
                .filter_map(|s| s.sound_clip_id.clone())
                .collect();
            let unlinked: Vec<_> = doc
                .project
                .audio_clips
                .iter()
                .filter(|clip| {
                    clip.kind == AudioClipKind::Sfx
                        && record.generated_audio_clip_ids.contains(&clip.id)
                        && !linked.contains(&clip.id)
                })
                .collect();
            if !unlinked.is_empty() {
                let structural = req.reorder_instance_ids.is_some()
                    || req.remove_instance_id.is_some()
                    || req.replace_slot.is_some()
                    || req.trim_instance.is_some();
                for old in &doc.project.sequence_instances {
                    if !structural
                        && req
                            .billboard_layer
                            .as_ref()
                            .is_some_and(|edit| edit.instance_id != old.id)
                    {
                        continue;
                    }
                    let start = before[&old.id];
                    let range = start..start + old.duration_flicks();
                    let mut matches = unlinked.iter().filter(|c| range.contains(&c.start_flicks));
                    if let (Some(clip), None) = (matches.next(), matches.next()) {
                        let scene = record
                            .billboard_layers
                            .entry(old.id.clone())
                            .or_insert_with(|| {
                                super::reel_styles::billboard_scene(doc, &occurrence_slot(old))
                            });
                        scene.sound_clip_id.get_or_insert_with(|| clip.id.clone());
                    }
                }
            }
            for (id, scene) in &mut record.billboard_layers {
                let Some(sound) = &scene.sound_clip_id else {
                    continue;
                };
                let old = doc
                    .project
                    .sequence_instances
                    .iter()
                    .find(|inst| &inst.id == id);
                let new = instances.iter().find(|inst| &inst.id == id);
                let keep = if let (Some(old), Some(new), Some(clip)) = (
                    old,
                    new,
                    working
                        .project
                        .audio_clips
                        .iter_mut()
                        .find(|c| &c.id == sound),
                ) {
                    let same_take = !req
                        .replace_slot
                        .as_ref()
                        .is_some_and(|r| r.target == *id || new.role.as_ref() == Some(&r.target));
                    let local =
                        clip.start_flicks - before[id] + old.start_flicks - new.start_flicks;
                    let trimmed = req
                        .trim_instance
                        .as_ref()
                        .is_some_and(|t| t.instance_id == *id);
                    if same_take && (!trimmed || (0..new.duration_flicks()).contains(&local)) {
                        let start = (after[id] + local).max(0);
                        clip.end_flicks = start + (clip.end_flicks - clip.start_flicks);
                        clip.start_flicks = start;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !keep {
                    working.project.audio_clips.retain(|c| &c.id != sound);
                    record.generated_audio_clip_ids.retain(|cid| cid != sound);
                    scene.sound_clip_id = None;
                }
            }
        }
        record
            .billboard_layers
            .retain(|id, _| instances.iter().any(|i| &i.id == id));
        for (index, inst) in instances.iter().enumerate() {
            if let Some(edit) = &req.billboard_layer
                && edit.instance_id != inst.id
                && req.replace_slot.is_none()
                && req.trim_instance.is_none()
                && req.premise_line.is_none()
                && req.reorder_instance_ids.is_none()
                && req.remove_instance_id.is_none()
            {
                continue;
            }
            let Some(pos) = working.project.media_overlays.iter().position(|o| {
                record.generated_overlay_ids.contains(&o.id)
                    && o.instance_id.as_ref() == Some(&inst.id)
            }) else {
                continue;
            };
            let slot = occurrence_slot(inst);
            {
                let fresh = super::reel_styles::billboard_scene(&working, &slot);
                let replacing = req
                    .replace_slot
                    .as_ref()
                    .is_some_and(|r| r.target == inst.id || inst.role.as_ref() == Some(&r.target));
                let scene = record
                    .billboard_layers
                    .entry(inst.id.clone())
                    .or_insert_with(|| fresh.clone());
                if req
                    .trim_instance
                    .as_ref()
                    .is_some_and(|tr| tr.instance_id == inst.id)
                    && let Some(old) = doc
                        .project
                        .sequence_instances
                        .iter()
                        .find(|s| s.id == inst.id)
                {
                    let original = PlannedSlot {
                        start_flicks: old.start_flicks,
                        end_flicks: old.end_flicks,
                        source_id: old.source_id.as_uuid().to_string(),
                        ..slot.clone()
                    };
                    if scene.caption == super::reel_styles::billboard_scene(doc, &original).caption
                    {
                        scene.caption.clone_from(&fresh.caption);
                    }
                    scene.word_starts_ms.clone_from(&fresh.word_starts_ms);
                    scene.punch_in_source_flicks = scene
                        .punch_in_source_flicks
                        .filter(|at| (*at >= inst.start_flicks) && (*at < inst.end_flicks));
                }
                if replacing {
                    scene.punch_in_source_flicks = None;
                    scene.headline = fresh.headline;
                    scene.caption = fresh.caption;
                    scene.word_starts_ms = fresh.word_starts_ms;
                } else if index == 0 && req.premise_line.is_some() {
                    scene.headline = fresh.headline;
                }
                if let Some(edit) = req
                    .billboard_layer
                    .as_ref()
                    .filter(|e| e.instance_id == inst.id)
                {
                    if let Some(at) = edit.punch_in_source_flicks
                        && at != -1
                        && !working.words.iter().any(|w| {
                            w.source_id == inst.source_id
                                && w.range.start().0 == at
                                && at >= inst.start_flicks
                                && w.range.end().0 <= inst.end_flicks
                        })
                    {
                        return Err(
                            "Choose a spoken word in this phrase for the camera push-in.".into(),
                        );
                    }
                    edit.apply(scene).map_err(|e| e.to_string())?;
                    if edit.headline.is_some() {
                        working.project.sequence_instances[index].label =
                            Some(scene.headline.clone());
                    }
                }
            }
            let file = super::reel_styles::render_shot(
                &working,
                record.billboard_layers.get(&slot.instance_id),
                &record.template_id,
                &slot,
                index,
                index + 1 == instances.len(),
                ctx,
                true,
            )?;
            let layer = &mut working.project.media_overlays[pos];
            layer.source_id = slot.source_id;
            layer.start_flicks = slot.start_flicks;
            layer.end_flicks = slot.end_flicks;
            layer.asset_path = file.to_string_lossy().into_owned();
        }
    }
    // Recompute edited length and align generated music clip duration
    let mut edited_cursor = 0_i64;
    let mut receipt_slots = Vec::with_capacity(working.project.sequence_instances.len());
    for inst in &working.project.sequence_instances {
        let dur = inst.duration_flicks();
        receipt_slots.push(ReceiptSlotSpan {
            instance_id: inst.id.clone(),
            role: inst.role.clone().unwrap_or_else(|| "shot".into()),
            source_id: inst.source_id.as_uuid().to_string(),
            source_start_flicks: inst.start_flicks,
            source_end_flicks: inst.end_flicks,
            edited_start_flicks: edited_cursor,
            edited_end_flicks: edited_cursor + dur,
            label: inst.label.clone(),
        });
        edited_cursor += dur;
    }
    let edited_total = edited_cursor.max(FLICKS_PER_SECOND / 2);
    let owned_audio: BTreeSet<&str> = record
        .generated_audio_clip_ids
        .iter()
        .map(String::as_str)
        .collect();
    for clip in &mut working.project.audio_clips {
        if (req.trim_instance.is_some()
            || req.remove_instance_id.is_some()
            || req.replace_slot.is_some())
            && owned_audio.contains(clip.id.as_str())
            && clip.kind == AudioClipKind::Music
        {
            clip.end_flicks = edited_total;
        }
    }

    let hook_text = record
        .generated_text_ids
        .first()
        .and_then(|tid| working.project.timed_texts.iter().find(|t| t.id == *tid))
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let hook_text_id = record.generated_text_ids.first().cloned();
    let generated_layer_ids: Vec<String> = record
        .generated_text_ids
        .iter()
        .chain(record.generated_audio_clip_ids.iter())
        .chain(record.generated_overlay_ids.iter())
        .cloned()
        .collect();

    working.project.applied_template = Some(record.clone());
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);
    working
        .validate()
        .map_err(|e| format!("Revised Reel recipe failed validation: {e}"))?;

    *doc = working;

    Ok(TemplateExecutionReceipt {
        template_id: record.template_id.clone(),
        template_name: record.template_name.clone(),
        recipe_version: record.recipe_version.unwrap_or_else(|| "1.0".into()),
        plan_id: record.plan_id.unwrap_or_default(),
        mode: record.mode.unwrap_or_else(|| "revised".into()),
        canvas: doc.project.canvas,
        parent_version_id: record.parent_version_id,
        child_version_id: record.child_version_id,
        pacing_cuts_added: 0,
        captions_enabled: doc.captions.enabled,
        filter_preset_id: doc
            .project
            .color_grades
            .first()
            .and_then(|g| g.preset_id.clone())
            .unwrap_or_else(|| "neutral".into()),
        graded_sources: doc.project.color_grades.len(),
        transition_kind: doc.project.transitions.first().map(|t| t.kind),
        transitions_applied: doc.project.transitions.len(),
        music_clip_added: doc
            .project
            .audio_clips
            .iter()
            .any(|c| c.kind == AudioClipKind::Music),
        music_muted,
        sfx_clips_added: doc
            .project
            .audio_clips
            .iter()
            .filter(|c| c.kind == AudioClipKind::Sfx)
            .count(),
        hook_text,
        hook_text_id,
        motion_animation_added: !doc.project.animations.is_empty(),
        zooms_added: doc.project.zoom_sections.len(),
        voice_polish_enabled: doc.project.voice_polish.enabled,
        slots: receipt_slots,
        generated_layer_ids,
        warnings,
        fit_reason: format!(
            "Revised active Reel recipe (edited length {:.2}s).",
            flicks_to_sec(edited_total)
        ),
        agent_follow_up_prompt: "Preview the revised child version or export to MP4.".into(),
    })
}

fn clean_block_owned_layers(working: &mut Document, block: &AppliedTemplateBlock) {
    clean_block_owned_layers_inner(working, block, false);
}

fn clean_block_owned_layers_inner(
    working: &mut Document,
    block: &AppliedTemplateBlock,
    ignore_manual_overrides: bool,
) {
    let overridden: BTreeSet<&str> = if ignore_manual_overrides {
        BTreeSet::new()
    } else {
        block.manual_overrides.keys().map(String::as_str).collect()
    };
    if !block.generated_instance_ids.is_empty() {
        let ids: BTreeSet<&str> = block
            .generated_instance_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .sequence_instances
            .retain(|inst| !ids.contains(inst.id.as_str()));
    }
    if !block.generated_audio_clip_ids.is_empty() {
        let ids: BTreeSet<&str> = block
            .generated_audio_clip_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .audio_clips
            .retain(|c| !ids.contains(c.id.as_str()));
    }
    if !block.generated_text_ids.is_empty() {
        let ids: BTreeSet<&str> = block
            .generated_text_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .timed_texts
            .retain(|t| !ids.contains(t.id.as_str()));
    }
    if !block.generated_zoom_ids.is_empty() {
        let ids: BTreeSet<&str> = block
            .generated_zoom_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .zoom_sections
            .retain(|z| !ids.contains(z.id.as_str()));
    }
    if !block.generated_animation_scopes.is_empty() {
        let scopes: BTreeSet<ClipScope> =
            block.generated_animation_scopes.iter().copied().collect();
        working
            .project
            .animations
            .retain(|a| !scopes.contains(&a.scope));
    }
    if !block.generated_overlay_ids.is_empty() {
        let ids: BTreeSet<&str> = block
            .generated_overlay_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !overridden.contains(*id))
            .collect();
        working
            .project
            .media_overlays
            .retain(|o| !ids.contains(o.id.as_str()));
    }
    if !block.generated_grade_source_ids.is_empty() {
        let sids: BTreeSet<&str> = block
            .generated_grade_source_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .color_grades
            .retain(|g| !sids.contains(g.source_id.as_str()));
    }
    if !block.generated_transition_ids.is_empty() {
        let tids: BTreeSet<&str> = block
            .generated_transition_ids
            .iter()
            .map(String::as_str)
            .collect();
        working
            .project
            .transitions
            .retain(|t| !tids.contains(t.id.as_str()));
    }
}

fn total_edited_flicks(doc: &Document) -> i64 {
    if !doc.project.sequence_instances.is_empty() {
        doc.project
            .sequence_instances
            .iter()
            .map(|inst| (inst.end_flicks - inst.start_flicks).max(0))
            .sum::<i64>()
            .max(FLICKS_PER_SECOND / 2)
    } else {
        doc.project
            .sources()
            .iter()
            .map(|s| s.duration.0)
            .sum::<i64>()
            .max(FLICKS_PER_SECOND / 2)
    }
}

fn build_color_grade_from_declarative(
    source_id: String,
    adj: &DeclarativeColorAdjustments,
) -> ColorGrade {
    let mut g = if let Some(ref pid) = adj.preset_id
        && let Some(preset) = find_filter_preset(pid)
    {
        preset.to_color_grade(source_id, adj.intensity.clamp(0.0, 1.0))
    } else {
        ColorGrade {
            source_id,
            scope: ColorGradeScope::AllTracks,
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temperature_k: 6500.0,
            tint: 0.0,
            lut_path: None,
            lut_intensity: 1.0,
            preset_id: None,
            intensity: adj.intensity.clamp(0.0, 1.0),
            portrait_background_blur: 0.0,
            dim_behind_overlay: 0.0,
        }
    };
    g.scope = ColorGradeScope::AllTracks;
    g.exposure = (g.exposure + adj.brightness).clamp(-2.0, 2.0);
    g.contrast = (g.contrast + adj.contrast).clamp(0.5, 2.0);
    g.saturation = (g.saturation + adj.saturation).clamp(0.0, 2.0);
    g.temperature_k = (g.temperature_k + adj.temperature).clamp(2500.0, 10_000.0);
    g
}

fn resolve_default_placement(
    slot_kind: TemplateSlotKind,
    requested: TemplatePlacement,
) -> TemplatePlacement {
    if requested != TemplatePlacement::Auto {
        return requested;
    }
    match slot_kind {
        TemplateSlotKind::Hook => TemplatePlacement::Start,
        TemplateSlotKind::Body | TemplateSlotKind::Closing => TemplatePlacement::Append,
        TemplateSlotKind::Look | TemplateSlotKind::Audio => TemplatePlacement::Range,
        TemplateSlotKind::FullReel => TemplatePlacement::ReplaceTimeline,
    }
}

const BODY_CONTINUATION_ROLE: &str = "body_continuation";

/// Preserve the creator's uncovered recording when applying a partial Hook or Closing block
/// to a chronological project (where `sequence_instances` starts empty), so applying a 3s Hook
/// never silently truncates a 20s+ video down to 3s.
fn build_hook_continuation_instances(
    working: &Document,
    new_instances: &[SequenceInstance],
) -> Vec<SequenceInstance> {
    let Some(last) = new_instances.last() else {
        return Vec::new();
    };
    let covered_sources: BTreeSet<SourceId> = new_instances.iter().map(|i| i.source_id).collect();
    let max_end_for_last = new_instances
        .iter()
        .filter(|i| i.source_id == last.source_id)
        .map(|i| i.end_flicks)
        .max()
        .unwrap_or(last.end_flicks);

    let mut out = Vec::new();
    let mut passed_last = false;
    for src in working.project.sources() {
        if working.cuts.excluded_sources().contains(&src.id) {
            continue;
        }
        if src.id == last.source_id {
            passed_last = true;
            if max_end_for_last < src.duration.0 {
                out.push(SequenceInstance {
                    id: format!("body-continuation-{}", Uuid::now_v7()),
                    source_id: src.id,
                    start_flicks: max_end_for_last,
                    end_flicks: src.duration.0,
                    role: Some(BODY_CONTINUATION_ROLE.into()),
                    label: None,
                });
            }
            continue;
        }
        if passed_last && !covered_sources.contains(&src.id) && src.duration.0 > 0 {
            out.push(SequenceInstance {
                id: format!("body-continuation-{}", Uuid::now_v7()),
                source_id: src.id,
                start_flicks: 0,
                end_flicks: src.duration.0,
                role: Some(BODY_CONTINUATION_ROLE.into()),
                label: None,
            });
        }
    }
    out
}

fn build_closing_prefix_instances(
    working: &Document,
    new_instances: &[SequenceInstance],
) -> Vec<SequenceInstance> {
    let Some(first) = new_instances.first() else {
        return Vec::new();
    };
    let min_start_for_first = new_instances
        .iter()
        .filter(|i| i.source_id == first.source_id)
        .map(|i| i.start_flicks)
        .min()
        .unwrap_or(first.start_flicks);

    let mut out = Vec::new();
    for src in working.project.sources() {
        if working.cuts.excluded_sources().contains(&src.id) {
            continue;
        }
        if src.id == first.source_id {
            if min_start_for_first > 0 {
                out.push(SequenceInstance {
                    id: format!("body-continuation-{}", Uuid::now_v7()),
                    source_id: src.id,
                    start_flicks: 0,
                    end_flicks: min_start_for_first,
                    role: Some(BODY_CONTINUATION_ROLE.into()),
                    label: None,
                });
            }
            break;
        }
        if src.duration.0 > 0 {
            out.push(SequenceInstance {
                id: format!("body-continuation-{}", Uuid::now_v7()),
                source_id: src.id,
                start_flicks: 0,
                end_flicks: src.duration.0,
                role: Some(BODY_CONTINUATION_ROLE.into()),
                label: None,
            });
        }
    }
    out
}

/// Core declarative block compiler used by single-template apply AND multi-template composition.
#[allow(clippy::too_many_arguments)]
fn apply_declarative_block_to_working(
    working: &mut Document,
    template: &VideoTemplate,
    plan: &ResolvedTemplatePlan,
    placement: TemplatePlacement,
    hook_title_override: Option<&str>,
    premise_override: Option<&str>,
    preserve_uncovered_recording: bool,
    ctx: &ToolContext<'_>,
) -> Result<
    (
        AppliedTemplateBlock,
        Vec<ReceiptSlotSpan>,
        String,
        Option<String>,
    ),
    String,
> {
    let decl = template
        .declarative
        .as_ref()
        .ok_or_else(|| format!("Template `{}` has no declarative recipe spec.", template.id))?;
    let eff_placement = resolve_default_placement(template.slot_kind, placement);

    let mut generated_instance_ids = Vec::new();
    let mut generated_text_ids = Vec::new();
    let mut generated_audio_clip_ids = Vec::new();
    let mut generated_zoom_ids = Vec::new();
    let mut generated_overlay_ids = Vec::new();
    let mut generated_grade_source_ids = Vec::new();
    let mut generated_transition_ids = Vec::new();
    let mut receipt_slots = Vec::new();

    // 1. Sequence instances (sequential blocks only; Look & Audio never replace timeline cuts)
    let (block_start_edited, block_end_edited) = if template.slot_kind.is_parallel_layer() {
        (0_i64, total_edited_flicks(working))
    } else {
        let mut new_instances = Vec::with_capacity(plan.slots.len());
        let mut block_dur = 0_i64;
        for slot in &plan.slots {
            let sid_uuid = Uuid::parse_str(&slot.source_id)
                .map_err(|_| format!("Invalid source UUID `{}` in plan.", slot.source_id))?;
            let sid = SourceId::try_from(sid_uuid)
                .map_err(|_| format!("Expected UUIDv7 source ID `{}`.", slot.source_id))?;
            let inst_id = format!("{}-{}", template.id, Uuid::now_v7());
            new_instances.push(SequenceInstance {
                id: inst_id.clone(),
                source_id: sid,
                start_flicks: slot.start_flicks,
                end_flicks: slot.end_flicks,
                role: Some(slot.role.clone()),
                label: slot.label.clone(),
            });
            generated_instance_ids.push(inst_id.clone());
            let dur = (slot.end_flicks - slot.start_flicks).max(1);
            receipt_slots.push(ReceiptSlotSpan {
                instance_id: inst_id,
                role: slot.role.clone(),
                source_id: slot.source_id.clone(),
                source_start_flicks: slot.start_flicks,
                source_end_flicks: slot.end_flicks,
                edited_start_flicks: block_dur,
                edited_end_flicks: block_dur + dur,
                label: slot.label.clone(),
            });
            block_dur += dur;
        }

        let was_empty = working.project.sequence_instances.is_empty();
        let start_offset = match eff_placement {
            TemplatePlacement::ReplaceTimeline => {
                working.project.sequence_instances = new_instances;
                working.project.applied_templates.clear();
                0
            }
            TemplatePlacement::Start => {
                let continuation = if preserve_uncovered_recording && was_empty {
                    build_hook_continuation_instances(working, &new_instances)
                } else {
                    Vec::new()
                };
                let mut combined = new_instances;
                if was_empty {
                    combined.extend(continuation);
                } else {
                    combined.append(&mut working.project.sequence_instances);
                }
                working.project.sequence_instances = combined;
                0
            }
            TemplatePlacement::Append | TemplatePlacement::Range | TemplatePlacement::Auto => {
                if preserve_uncovered_recording && template.slot_kind == TemplateSlotKind::Closing {
                    if was_empty {
                        let prefix = build_closing_prefix_instances(working, &new_instances);
                        working.project.sequence_instances.extend(prefix);
                    } else if let Some(first_new) = new_instances.first()
                        && let Some(last_existing) = working.project.sequence_instances.last_mut()
                        && last_existing.role.as_deref() == Some(BODY_CONTINUATION_ROLE)
                        && last_existing.source_id == first_new.source_id
                        && first_new.start_flicks > last_existing.start_flicks
                        && first_new.start_flicks < last_existing.end_flicks
                    {
                        last_existing.end_flicks = first_new.start_flicks;
                    }
                }
                let prior_dur = if working.project.sequence_instances.is_empty() {
                    0
                } else {
                    total_edited_flicks(working)
                };
                working.project.sequence_instances.extend(new_instances);
                prior_dur
            }
        };

        for rs in &mut receipt_slots {
            rs.edited_start_flicks += start_offset;
            rs.edited_end_flicks += start_offset;
        }
        (
            start_offset,
            start_offset + block_dur.max(FLICKS_PER_SECOND / 5),
        )
    };

    // 2. Framing (letterbox 16:9 cinema vs full-bleed 9:16 fill)
    if decl.letterbox_16x9 {
        let sids: Vec<SourceId> = working.project.sources().iter().map(|s| s.id).collect();
        for sid in sids {
            let mut framing = working
                .project
                .sources()
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.framing.clone())
                .unwrap_or_default();
            framing.mode = FramingMode::Fit;
            let _ = working.project.set_source_framing(sid, framing);
        }
    }

    // 3. Color grading (Looks, B&W opener, or styled blocks)
    if let Some(ref adj) = decl.color {
        let target_sids: Vec<String> =
            if template.slot_kind == TemplateSlotKind::Look || receipt_slots.is_empty() {
                working
                    .project
                    .sources()
                    .iter()
                    .map(|s| s.id.as_uuid().to_string())
                    .collect()
            } else {
                let mut set = BTreeSet::new();
                for rs in &receipt_slots {
                    set.insert(rs.source_id.clone());
                }
                set.into_iter().collect()
            };
        for sid in target_sids {
            working.project.color_grades.retain(|g| g.source_id != sid);
            working
                .project
                .color_grades
                .push(build_color_grade_from_declarative(sid.clone(), adj));
            generated_grade_source_ids.push(sid);
        }
    }

    // 4. Transitions on internal seams of this block
    if let Some(tr_kind) = decl.transition_kind
        && receipt_slots.len() >= 2
    {
        let inst_positions: HashMap<&str, usize> = working
            .project
            .sequence_instances
            .iter()
            .enumerate()
            .map(|(i, inst)| (inst.id.as_str(), i))
            .collect();
        let dur_ms = decl.transition_ms.clamp(150, 1500);
        for pair in receipt_slots.windows(2) {
            let Some(&idx) = inst_positions.get(pair[0].instance_id.as_str()) else {
                continue;
            };
            let seam = idx as u32;
            if working
                .project
                .transitions
                .iter()
                .any(|t| t.seam_index == seam)
            {
                continue;
            }
            let tid = Uuid::now_v7().to_string();
            working.project.transitions.push(ClipTransition {
                id: tid.clone(),
                seam_index: seam,
                kind: if decl.blackout_strobe {
                    TransitionKind::DipToBlack
                } else {
                    tr_kind
                },
                duration_ms: dur_ms,
                left_instance_id: Some(pair[0].instance_id.clone()),
                right_instance_id: Some(pair[1].instance_id.clone()),
                label: None,
                audio_lead_in_ms: 0,
                audio_trail_ms: 0,
                stinger_overlay_path: None,
                paired_sfx_id: None,
            });
            generated_transition_ids.push(tid);
        }
    }

    // 5. Optional ZoomSection punch-in (e.g. Prop Callout Lean-In hook)
    if let Some(scale) = decl.zoom_scale
        && let Some(first_slot) = receipt_slots.first()
    {
        let clamped_scale = scale.clamp(1.1, 3.0);
        let zid = Uuid::now_v7().to_string();
        let dur = (first_slot.source_end_flicks - first_slot.source_start_flicks).max(1);
        working.project.zoom_sections.push(ZoomSection {
            id: zid.clone(),
            source_id: first_slot.source_id.clone(),
            start_flicks: first_slot.source_start_flicks,
            end_flicks: first_slot.source_start_flicks + dur,
            focus_x: 0.5,
            focus_y: 0.42,
            scale: clamped_scale,
            ease_in_ms: 220,
            ease_out_ms: 260,
            easing: ZoomEasing::SmoothSpring,
            follow_cursor: false,
            origin: super::zoom::ZoomOrigin::Agent,
            label: None,
            start_scale: None,
            end_scale: None,
            start_focus_x: None,
            start_focus_y: None,
            end_focus_x: None,
            end_focus_y: None,
        });
        generated_zoom_ids.push(zid);
    }

    // 6. Optional 5-Panel Rounded Bento Grid overlays (Reel 11 layout)
    if decl.bento_grid_panels == Some(5) && !working.project.sources().is_empty() {
        let bento_rects: [(f64, f64, f64, f64); 5] = [
            (0.03, 0.04, 0.94, 0.27), // Row 1: full-width landscape card
            (0.03, 0.33, 0.43, 0.36), // Row 2 Left: tall portrait card
            (0.49, 0.33, 0.48, 0.17), // Row 2 Right Top: landscape card
            (0.49, 0.52, 0.48, 0.17), // Row 2 Right Bottom: landscape card
            (0.03, 0.71, 0.94, 0.25), // Row 3: full-width landscape card
        ];
        let sources: Vec<(String, String, i64)> = working
            .project
            .sources()
            .iter()
            .map(|s| {
                (
                    s.id.as_uuid().to_string(),
                    s.path.to_string_lossy().into_owned(),
                    s.duration.0,
                )
            })
            .collect();
        let anchor_src = &sources[0];
        let span_end = (sec_to_flicks(decl.target_duration_ms as f64 / 1000.0))
            .min(anchor_src.2)
            .max(1);
        for (panel_idx, &(x, y, w, h)) in bento_rects.iter().enumerate() {
            let panel_src = &sources[panel_idx % sources.len()];
            let oid = Uuid::now_v7().to_string();
            working.project.media_overlays.push(MediaOverlay {
                instance_id: None,
                id: oid.clone(),
                source_id: anchor_src.0.clone(),
                asset_path: panel_src.1.clone(),
                kind: OverlayKind::FloatingCard,
                start_flicks: 0,
                end_flicks: span_end,
                track_index: 0,
                source_offset_flicks: 0,
                x,
                y,
                width: w,
                height: h,
                corner_radius: 0.08,
                shadow_opacity: 0.25,
                opacity: 1.0,
                fade_ms: 140,
                mute_overlay_audio: panel_idx > 0,
                cutaway_mode: crate::model::overlay::CutawayMode::FloatingCard,
                frame_style: crate::model::overlay::OverlayFrameStyle::RoundedShadow,
                ken_burns: None,
                behind_subject: false,
                graphic_asset_id: None,
                anchor: crate::model::overlay::GraphicAnchor::default(),
                scale: 1.0,
                rotation_deg: 0.0,
                source_in_ms: 0,
                source_out_ms: None,
                z_index: 0,
            });
            generated_overlay_ids.push(oid);
        }
    }

    // 7. Declarative TimedText cues mapped across this block's slots
    let mut hook_text = String::new();
    let mut hook_text_id = None;
    let override_text = hook_title_override
        .or(premise_override)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let block_dur_flicks = (block_end_edited - block_start_edited).max(FLICKS_PER_SECOND / 2);
    for (idx, cue) in decl.text_cues.iter().enumerate() {
        let display_text = if idx == 0 {
            override_text.unwrap_or(&cue.text).to_string()
        } else {
            cue.text.clone()
        };
        if display_text.trim().is_empty() {
            continue;
        }
        let target_slot = if receipt_slots.is_empty() {
            None
        } else {
            Some(&receipt_slots[idx.min(receipt_slots.len() - 1)])
        };
        let (src_id, start_f, end_f, inst_id) = if let Some(slot) = target_slot {
            let s_dur = (slot.source_end_flicks - slot.source_start_flicks).max(1);
            let f0 = if receipt_slots.len() == 1 {
                slot.source_start_flicks
                    + (s_dur as f64 * cue.start_fraction.clamp(0.0, 0.95)).round() as i64
            } else {
                slot.source_start_flicks
            };
            let f1 = if receipt_slots.len() == 1 {
                (slot.source_start_flicks
                    + (s_dur as f64 * cue.end_fraction.clamp(0.05, 1.0)).round() as i64)
                    .max(f0 + 1)
                    .min(slot.source_end_flicks)
            } else {
                slot.source_end_flicks
            };
            (
                slot.source_id.clone(),
                f0,
                f1,
                Some(slot.instance_id.clone()),
            )
        } else if let Some(src) = working.project.sources().first() {
            let s_dur = src.duration.0.max(1);
            let f0 = (s_dur as f64 * cue.start_fraction.clamp(0.0, 0.95)).round() as i64;
            let f1 = ((s_dur as f64 * cue.end_fraction.clamp(0.05, 1.0)).round() as i64)
                .max(f0 + 1)
                .min(s_dur);
            (src.id.as_uuid().to_string(), f0, f1, None)
        } else {
            continue;
        };

        let mut style = cue.style.clone();
        style.weight = normalize_text_weight(style.weight);
        style.size = style.size.clamp(20.0, 144.0);
        let tid = Uuid::now_v7().to_string();
        working.project.timed_texts.push(TimedText {
            id: tid.clone(),
            source_id: src_id,
            start_flicks: start_f,
            end_flicks: end_f,
            text: display_text.clone(),
            x: cue.x.clamp(-1.0, 1.0),
            y: cue.y.clamp(-1.0, 1.0),
            width: cue.width.clamp(0.06, 1.0),
            style,
            instance_id: inst_id,
            label: None,
            behind_subject: false,
            ..TimedText::default()
        });
        generated_text_ids.push(tid.clone());
        if idx == 0 {
            hook_text = display_text;
            hook_text_id = Some(tid);
        }
    }

    // 8. A2 Music & Transition SFX Cues
    let cache_dir = resolve_audio_cache_dir(ctx);
    let library = builtin_audio_library();
    if !plan.audio_policy.muted
        && let Some(music_id) = decl
            .music_library_id
            .as_deref()
            .or(plan.audio_policy.music_library_id.as_deref())
        && let Some(track) = library.iter().find(|t| t.id == music_id)
    {
        strip_prior_template_music_clips(working);
        let wav_path = ensure_library_wav(music_id, &cache_dir)
            .map_err(|e| format!("Could not materialize audio bed `{music_id}`: {e}"))?;
        let cid = Uuid::now_v7().to_string();
        working.project.audio_clips.push(AudioTrackClip {
            id: cid.clone(),
            library_id: Some(music_id.to_string()),
            asset_path: wav_path.to_string_lossy().into_owned(),
            title: track.title.clone(),
            kind: AudioClipKind::Music,
            start_flicks: block_start_edited,
            end_flicks: block_end_edited.max(block_start_edited + FLICKS_PER_SECOND / 2),
            source_offset_flicks: 0,
            gain_db: decl.music_gain_db,
            ducking_db: decl.music_ducking_db,
            fade_in_ms: 180,
            fade_out_ms: 360,
            loop_to_fit: true,
            muted: false,
            anchor: None,
            label: None,
            end_mode: Default::default(),
            ..Default::default()
        });
        generated_audio_clip_ids.push(cid);
    }

    for sfx_cue in &decl.sfx_cues {
        let Some(track) = library.iter().find(|t| t.id == sfx_cue.library_id) else {
            continue;
        };
        let wav_path = ensure_library_wav(&track.id, &cache_dir)
            .map_err(|e| format!("Could not materialize SFX `{}`: {e}", track.id))?;
        let dur_flicks = (i64::from(track.duration_ms.max(120)) * FLICKS_PER_SECOND) / 1000;
        let positions: Vec<i64> = if sfx_cue.on_every_cut && receipt_slots.len() >= 2 {
            receipt_slots
                .iter()
                .skip(1)
                .take(8)
                .map(|rs| (rs.edited_start_flicks - dur_flicks / 3).max(0))
                .collect()
        } else {
            let offset =
                (block_dur_flicks as f64 * sfx_cue.offset_fraction.clamp(0.0, 1.0)).round() as i64;
            vec![(block_start_edited + offset).max(0)]
        };
        for start in positions {
            let cid = Uuid::now_v7().to_string();
            working.project.audio_clips.push(AudioTrackClip {
                id: cid.clone(),
                library_id: Some(track.id.clone()),
                asset_path: wav_path.to_string_lossy().into_owned(),
                title: track.title.clone(),
                kind: AudioClipKind::Sfx,
                start_flicks: start,
                end_flicks: start + dur_flicks,
                source_offset_flicks: 0,
                gain_db: sfx_cue.gain_db,
                ducking_db: 0.0,
                fade_in_ms: 10,
                fade_out_ms: 35,
                loop_to_fit: false,
                muted: false,
                anchor: None,
                label: None,
                end_mode: Default::default(),
                ..Default::default()
            });
            generated_audio_clip_ids.push(cid);
        }
    }

    if decl.enable_captions && !working.words.is_empty() {
        working.captions.enabled = true;
    }

    let block = AppliedTemplateBlock {
        block_id: Uuid::now_v7().to_string(),
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        slot_kind: template.slot_kind,
        placement: eff_placement,
        applied_at: Utc::now().to_rfc3339(),
        recipe_version: template.recipe_version.clone(),
        plan_id: Some(plan.plan_id.clone()),
        start_edited_flicks: block_start_edited,
        end_edited_flicks: block_end_edited,
        generated_instance_ids,
        generated_audio_clip_ids,
        generated_text_ids,
        generated_zoom_ids,
        generated_animation_scopes: vec![],
        generated_overlay_ids,
        generated_grade_source_ids,
        generated_transition_ids,
        manual_overrides: BTreeMap::new(),
    };
    working.project.applied_templates.push(block.clone());
    Ok((block, receipt_slots, hook_text, hook_text_id))
}

fn apply_declarative_plan_to_document(
    doc: &mut Document,
    template: &VideoTemplate,
    plan: &ResolvedTemplatePlan,
    ctx: &ToolContext<'_>,
    create_child_version: bool,
) -> Result<TemplateExecutionReceipt, String> {
    let mut working = doc.clone();
    let (parent_version_id, child_version_id) = if create_child_version {
        let child_name = format!("{} ({})", template.name, template.slot_kind.label());
        let (p_id, c_id) = versions::begin_recipe_child_version_from(
            &mut working,
            child_name,
            doc.project.canvas,
            plan.base_version_id.as_deref(),
        )?;
        strip_all_prior_template_layers(&mut working);
        (Some(p_id), Some(c_id))
    } else {
        let p_id = working
            .project
            .applied_template
            .as_ref()
            .and_then(|r| r.parent_version_id.clone());
        let c_id = working.project.active_version_id.clone();
        // If replacing an existing block of the same slot_kind (e.g. swapping Hook or Look), remove only that prior block!
        if let Some(pos) = working.project.applied_templates.iter().position(|b| {
            b.slot_kind == template.slot_kind && b.slot_kind != TemplateSlotKind::Body
        }) {
            let old = working.project.applied_templates.remove(pos);
            clean_block_owned_layers(&mut working, &old);
        }
        (p_id, c_id)
    };

    let (block, receipt_slots, hook_text, hook_text_id) = apply_declarative_block_to_working(
        &mut working,
        template,
        plan,
        TemplatePlacement::Auto,
        plan.premise_line.as_deref(),
        plan.premise_line.as_deref(),
        true,
        ctx,
    )?;
    prune_orphaned_transitions(&mut working);

    working.project.applied_template = Some(AppliedTemplateRecord {
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        applied_at: block.applied_at.clone(),
        recipe_version: Some(template.recipe_version.clone()),
        plan_id: Some(plan.plan_id.clone()),
        parent_version_id: parent_version_id.clone(),
        child_version_id: child_version_id.clone(),
        mode: Some(plan.mode.clone()),
        generated_instance_ids: block.generated_instance_ids.clone(),
        generated_audio_clip_ids: block.generated_audio_clip_ids.clone(),
        generated_text_ids: block.generated_text_ids.clone(),
        generated_zoom_ids: block.generated_zoom_ids.clone(),
        generated_animation_scopes: vec![],
        generated_overlay_ids: block.generated_overlay_ids.clone(),
        generated_grade_source_ids: block.generated_grade_source_ids.clone(),
        generated_transition_ids: block.generated_transition_ids.clone(),
        billboard_layers: BTreeMap::new(),
        manual_overrides: BTreeMap::new(),
    });
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);
    working
        .validate()
        .map_err(|e| format!("Template `{}` failed validation: {e}", template.id))?;
    *doc = working;

    let generated_layer_ids: Vec<String> = block
        .generated_text_ids
        .iter()
        .chain(block.generated_audio_clip_ids.iter())
        .chain(block.generated_overlay_ids.iter())
        .chain(block.generated_zoom_ids.iter())
        .cloned()
        .collect();
    let sfx_clips_added = doc
        .project
        .audio_clips
        .iter()
        .filter(|c| block.generated_audio_clip_ids.contains(&c.id) && c.kind == AudioClipKind::Sfx)
        .count();
    let music_clip_added =
        doc.project.audio_clips.iter().any(|c| {
            block.generated_audio_clip_ids.contains(&c.id) && c.kind == AudioClipKind::Music
        });
    Ok(TemplateExecutionReceipt {
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        plan_id: plan.plan_id.clone(),
        mode: plan.mode.clone(),
        canvas: doc.project.canvas,
        parent_version_id,
        child_version_id,
        pacing_cuts_added: 0,
        captions_enabled: doc.captions.enabled,
        filter_preset_id: template
            .declarative
            .as_ref()
            .and_then(|d| d.color.as_ref())
            .and_then(|c| c.preset_id.clone())
            .unwrap_or_else(|| "neutral".into()),
        graded_sources: block.generated_grade_source_ids.len(),
        transition_kind: template
            .declarative
            .as_ref()
            .and_then(|d| d.transition_kind),
        transitions_applied: block.generated_transition_ids.len(),
        music_clip_added,
        music_muted: plan.audio_policy.muted,
        sfx_clips_added,
        hook_text,
        hook_text_id,
        motion_animation_added: false,
        zooms_added: block.generated_zoom_ids.len(),
        voice_polish_enabled: doc.project.voice_polish.enabled,
        slots: receipt_slots,
        generated_layer_ids,
        warnings: plan.warnings.clone(),
        fit_reason: plan.fit_reason.clone(),
        agent_follow_up_prompt: template.agent_creative_directives.clone(),
    })
}

/// Compose multiple templates (e.g. Hook + Body + Closing + Look + Audio) atomically on one timeline.
pub fn compose_templates_on_document(
    doc: &mut Document,
    requests: &[ComposeBlockRequest],
    base_revision: u64,
    ctx: &ToolContext<'_>,
    create_child_version: bool,
) -> Result<ComposeTemplatesReceipt, String> {
    if requests.is_empty() {
        return Err("At least one template block is required for compose_video_templates.".into());
    }
    let allow_beta = is_beta_enabled();
    // Validate ALL templates & canvas compatibility before mutating anything.
    let mut resolved: Vec<(VideoTemplate, &ComposeBlockRequest)> =
        Vec::with_capacity(requests.len());
    for req in requests {
        let tpl = match lookup_video_template(&req.template_id, allow_beta) {
            TemplateLookup::Active(t) => t,
            TemplateLookup::Retired { normalized_id } => {
                return Err(retired_template_message(&normalized_id));
            }
            TemplateLookup::Unknown => {
                return Err(format!("Unknown video template `{}`.", req.template_id));
            }
        };
        if !is_template_allowed_for_project(&tpl, &doc.project) {
            return Err(canvas_mismatch_message(&tpl, &doc.project));
        }
        resolved.push((tpl, req));
    }

    let mut working = doc.clone();
    let (parent_version_id, child_version_id) = if create_child_version {
        let label = resolved
            .iter()
            .map(|(t, _)| t.name.as_str())
            .take(3)
            .collect::<Vec<_>>()
            .join(" + ");
        let (p_id, c_id) = versions::begin_recipe_child_version_from(
            &mut working,
            label,
            doc.project.canvas,
            None,
        )?;
        strip_all_prior_template_layers(&mut working);
        working.project.sequence_instances.clear();
        (Some(p_id), Some(c_id))
    } else {
        let p_id = working
            .project
            .applied_template
            .as_ref()
            .and_then(|r| r.parent_version_id.clone());
        let c_id = working.project.active_version_id.clone();
        (p_id, c_id)
    };

    let has_body_or_full = resolved.iter().any(|(t, _)| {
        matches!(
            t.slot_kind,
            TemplateSlotKind::Body | TemplateSlotKind::FullReel
        )
    });
    let preserve_uncovered_recording = !has_body_or_full;

    let mut warnings = Vec::new();
    for (tpl, req) in &resolved {
        let opts = PlanRequestOptions {
            premise_line: req.premise_line.clone(),
            hook_title: req.hook_title.clone(),
            selected_range: req.selected_range.clone(),
            mute_music: req.mute_music,
            include_beta: allow_beta,
            ..Default::default()
        };
        let plan = plan_reel_recipe(&working, base_revision, &tpl.id, &opts, ctx)
            .map_err(|e| format!("Failed planning `{}`: {e:?}", tpl.id))?;
        warnings.extend(plan.warnings.clone());
        if tpl.declarative.is_some() {
            let placement = if req.placement == TemplatePlacement::Auto {
                match tpl.slot_kind {
                    TemplateSlotKind::Hook => TemplatePlacement::Start,
                    TemplateSlotKind::Body | TemplateSlotKind::Closing => TemplatePlacement::Append,
                    TemplateSlotKind::Look | TemplateSlotKind::Audio => TemplatePlacement::Range,
                    TemplateSlotKind::FullReel => TemplatePlacement::Append,
                }
            } else {
                req.placement
            };
            apply_declarative_block_to_working(
                &mut working,
                tpl,
                &plan,
                placement,
                req.hook_title.as_deref(),
                req.premise_line.as_deref(),
                preserve_uncovered_recording,
                ctx,
            )?;
        } else {
            // Legacy whole-video recipe composed directly into the sequence
            let prior = working.project.applied_templates.clone();
            let mut sub_doc = working.clone();
            apply_resolved_plan_to_document(&mut sub_doc, &plan, ctx, false)?;
            working = sub_doc;
            if let Some(last) = working.project.applied_templates.pop() {
                let mut merged = prior;
                merged.push(last);
                working.project.applied_templates = merged;
            }
        }
    }

    prune_orphaned_transitions(&mut working);

    if let Some(first) = working.project.applied_templates.first() {
        working.project.applied_template = Some(AppliedTemplateRecord {
            template_id: first.template_id.clone(),
            template_name: first.template_name.clone(),
            applied_at: first.applied_at.clone(),
            recipe_version: Some(first.recipe_version.clone()),
            plan_id: first.plan_id.clone(),
            parent_version_id: parent_version_id.clone(),
            child_version_id: child_version_id.clone(),
            mode: Some("composed".into()),
            generated_instance_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_instance_ids.clone())
                .collect(),
            generated_audio_clip_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_audio_clip_ids.clone())
                .collect(),
            generated_text_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_text_ids.clone())
                .collect(),
            generated_zoom_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_zoom_ids.clone())
                .collect(),
            generated_animation_scopes: vec![],
            generated_overlay_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_overlay_ids.clone())
                .collect(),
            generated_grade_source_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_grade_source_ids.clone())
                .collect(),
            generated_transition_ids: working
                .project
                .applied_templates
                .iter()
                .flat_map(|b| b.generated_transition_ids.clone())
                .collect(),
            billboard_layers: BTreeMap::new(),
            manual_overrides: BTreeMap::new(),
        });
    }

    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);
    working
        .validate()
        .map_err(|e| format!("Composed template stack failed validation: {e}"))?;
    let total = total_edited_flicks(&working);
    let blocks = working.project.applied_templates.clone();
    *doc = working;

    Ok(ComposeTemplatesReceipt {
        parent_version_id,
        child_version_id,
        canvas: doc.project.canvas,
        blocks,
        total_edited_flicks: total,
        warnings,
    })
}

/// Remove a single applied template block and all layers owned by it without touching sibling blocks.
pub fn remove_template_block_on_document(
    doc: &mut Document,
    block_id: &str,
) -> Result<AppliedTemplateBlock, String> {
    let mut working = doc.clone();
    let Some(pos) = working
        .project
        .applied_templates
        .iter()
        .position(|b| b.block_id == block_id)
    else {
        return Err(format!("No applied template block matches `{block_id}`."));
    };
    let removed = working.project.applied_templates.remove(pos);
    clean_block_owned_layers(&mut working, &removed);
    if working.project.applied_templates.is_empty() {
        working.project.applied_template = None;
        if working
            .project
            .sequence_instances
            .iter()
            .all(|inst| inst.role.as_deref() == Some(BODY_CONTINUATION_ROLE))
        {
            working.project.sequence_instances.clear();
        }
    }
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);
    working
        .validate()
        .map_err(|e| format!("Removing template block failed validation: {e}"))?;
    *doc = working;
    Ok(removed)
}

/// Swap a single applied template block for a replacement template while preserving all sibling blocks.
pub fn swap_template_block_on_document(
    doc: &mut Document,
    block_id: &str,
    new_template_id: &str,
    hook_title: Option<&str>,
    premise_line: Option<&str>,
    base_revision: u64,
    ctx: &ToolContext<'_>,
) -> Result<AppliedTemplateBlock, String> {
    let allow_beta = is_beta_enabled();
    let replacement = match lookup_video_template(new_template_id, allow_beta) {
        TemplateLookup::Active(t) => t,
        TemplateLookup::Retired { normalized_id } => {
            return Err(retired_template_message(&normalized_id));
        }
        TemplateLookup::Unknown => {
            return Err(format!("Unknown video template `{new_template_id}`."));
        }
    };
    if !is_template_allowed_for_project(&replacement, &doc.project) {
        return Err(canvas_mismatch_message(&replacement, &doc.project));
    }

    let mut working = doc.clone();
    let Some(pos) = working
        .project
        .applied_templates
        .iter()
        .position(|b| b.block_id == block_id)
    else {
        return Err(format!("No applied template block matches `{block_id}`."));
    };
    let old = working.project.applied_templates.remove(pos);
    clean_block_owned_layers(&mut working, &old);

    let opts = PlanRequestOptions {
        premise_line: premise_line.map(str::to_string),
        hook_title: hook_title.map(str::to_string),
        include_beta: allow_beta,
        ..Default::default()
    };
    let plan = plan_reel_recipe(&working, base_revision, &replacement.id, &opts, ctx)
        .map_err(|e| format!("Failed planning replacement `{}`: {e:?}", replacement.id))?;
    let (new_block, _, _, _) = apply_declarative_block_to_working(
        &mut working,
        &replacement,
        &plan,
        old.placement,
        hook_title,
        premise_line,
        true,
        ctx,
    )?;
    working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
    versions::sync_active_version_slot(&mut working);
    working
        .validate()
        .map_err(|e| format!("Swapped template block failed validation: {e}"))?;
    *doc = working;
    Ok(new_block)
}

use std::collections::HashMap;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_catalog_orders_curated_and_styles_first_legacy_last_and_retires_all_eight_ids() {
        let launch = builtin_video_template_specs_with_beta(false);
        let launch_ids: Vec<&str> = launch.iter().map(|t| t.id.as_str()).collect();
        let mut expected: Vec<&str> = CURATED_PORTRAIT_9X16_TEMPLATE_IDS.to_vec();
        expected.extend_from_slice(&LAUNCH_VIDEO_TEMPLATE_IDS);
        expected.extend_from_slice(&LEGACY_VIDEO_TEMPLATE_IDS);
        assert_eq!(launch_ids, expected);
        // Verify curated templates + native portrait styles are non-legacy at top and legacy 3 are at the bottom
        let non_legacy_count =
            CURATED_PORTRAIT_9X16_TEMPLATE_IDS.len() + LAUNCH_VIDEO_TEMPLATE_IDS.len();
        assert!(launch[..non_legacy_count].iter().all(|t| !t.is_legacy));
        assert!(launch[non_legacy_count..].iter().all(|t| t.is_legacy));

        let beta = builtin_video_template_specs_with_beta(true);
        let beta_ids: Vec<&str> = beta.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(beta_ids[..launch_ids.len()], launch_ids);
        assert_eq!(beta_ids.last(), Some(&BETA_VIDEO_TEMPLATE_ID));

        for retired in RETIRED_VIDEO_TEMPLATE_IDS {
            assert!(!beta_ids.contains(&retired));
            assert!(matches!(
                lookup_video_template(retired, true),
                TemplateLookup::Retired { .. }
            ));
            let messy = format!("  {}  ", retired.to_ascii_uppercase());
            assert!(matches!(
                lookup_video_template(&messy, false),
                TemplateLookup::Retired { .. }
            ));
        }
        assert!(matches!(
            lookup_video_template("month_in_moments", false),
            TemplateLookup::Unknown
        ));
        assert!(matches!(
            lookup_video_template("not_a_real_recipe", true),
            TemplateLookup::Unknown
        ));
    }
}
