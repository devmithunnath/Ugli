//! Core data model for Ugli Editing DNA, Brand Kit, Context Playbooks, and Adaptive Memory v2.
use crate::model::{
    audio_mix::{
        AudioEndMode, MAX_DUCKING_DB, MAX_TRACK_GAIN_DB, MIN_DUCKING_DB, MIN_TRACK_GAIN_DB,
    },
    project::{Project, ProjectCanvas},
    transition::{MAX_TRANSITION_MS, MIN_TRANSITION_MS, TransitionKind},
};
use crate::settings::memory::FeedbackSignalKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use uuid::Uuid;

pub const EDITING_DNA_SCHEMA_VERSION: u32 = 2;
pub const UGLISTYLE_SCHEMA_VERSION: u32 = 1;

pub const GLOBAL_DEFAULT_PLAYBOOK_ID: &str = "global_default";
pub const PLAYBOOK_REELS_9X16_ID: &str = "reels_9x16";
pub const PLAYBOOK_DEMO_16X9_ID: &str = "demo_16x9";
pub const PLAYBOOK_TALKING_HEAD_16X9_ID: &str = "talking_head_16x9";
pub const PLAYBOOK_SCREEN_TUTORIAL_ID: &str = "screen_tutorial";

pub const DEFAULT_PRIMARY_ACCENT_HEX: &str = "#FF5500";
pub const DEFAULT_SECONDARY_TEXT_HEX: &str = "#FBE8C2";
pub const DEFAULT_SURFACE_HEX: &str = "#141416";

pub const MAX_CUSTOM_PLAYBOOKS: usize = 32;
pub const MAX_OBSERVED_SIGNALS: usize = 400;
pub const MAX_LEARNED_RULES_V2: usize = 256;
pub const MAX_PINNED_NOTES_PER_PLAYBOOK: usize = 24;
pub const MAX_TEXT_FIELD_LEN: usize = 160;
pub const MAX_NOTE_LEN: usize = 280;

#[derive(Debug, thiserror::Error)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum EditingDnaError {
    #[error("Ugli couldn't read or save your Editing DNA store: {message}")]
    Storage { message: String },
    #[error("Invalid Editing DNA field `{field}`: {message}")]
    Invalid { field: String, message: String },
    #[error("Item not found: {message}")]
    NotFound { message: String },
    #[error("This Editing DNA file requires a newer version of Ugli (schema v{version}).")]
    NewerSchema { version: u32 },
}

impl EditingDnaError {
    pub fn storage(msg: impl Into<String>) -> Self {
        Self::Storage {
            message: msg.into(),
        }
    }

    pub fn invalid(field: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::Invalid {
            field: field.into(),
            message: msg.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound {
            message: msg.into(),
        }
    }
}

pub fn is_valid_hex_color(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

pub fn normalize_hex_color(raw: &str) -> Option<String> {
    let s = raw.trim();
    if is_valid_hex_color(s) {
        Some(s.to_ascii_uppercase())
    } else {
        None
    }
}

pub fn sanitize_text(field: &str, raw: &str, max_len: usize) -> Result<String, EditingDnaError> {
    let trimmed = raw.trim();
    if trimmed.len() > max_len {
        return Err(EditingDnaError::invalid(
            field,
            format!("must be at most {max_len} bytes"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(EditingDnaError::invalid(
            field,
            "must not contain control characters",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn sanitize_optional_text(
    field: &str,
    raw: Option<&str>,
    max_len: usize,
) -> Result<Option<String>, EditingDnaError> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let clean = sanitize_text(field, s, max_len)?;
            if clean.is_empty() {
                Ok(None)
            } else {
                Ok(Some(clean))
            }
        }
    }
}

pub fn is_valid_slug(raw: &str) -> bool {
    let s = raw.trim();
    (2..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn slugify_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    while out.ends_with('_') || out.ends_with('-') {
        out.pop();
    }
    if out.len() < 2 {
        format!("custom_{}", &Uuid::now_v7().simple().to_string()[..8])
    } else {
        out
    }
}

pub fn is_builtin_playbook_id(id: &str) -> bool {
    matches!(
        id,
        GLOBAL_DEFAULT_PLAYBOOK_ID
            | PLAYBOOK_REELS_9X16_ID
            | PLAYBOOK_DEMO_16X9_ID
            | PLAYBOOK_TALKING_HEAD_16X9_ID
            | PLAYBOOK_SCREEN_TUTORIAL_ID
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum FontFamily {
    #[default]
    Sans,
    Serif,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum SilenceMode {
    Natural,
    Fast,
    Faster,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum MotionPlacement {
    Auto,
    Top,
    Center,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum SfxIntensity {
    None,
    Subtle,
    Punchy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    Pinned,
    Observed,
    ExtractedFromProject,
    ImportedStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum RuleStatus {
    PendingSuggestion,
    Active,
    Dismissed,
    Superseded,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum SourceModality {
    #[default]
    Unknown,
    TalkingHead,
    ScreenOnly,
    CameraAndScreen,
    ScreenTutorial,
}

fn default_primary_accent() -> String {
    DEFAULT_PRIMARY_ACCENT_HEX.to_string()
}

fn default_secondary_text() -> String {
    DEFAULT_SECONDARY_TEXT_HEX.to_string()
}

fn default_surface_hex() -> String {
    DEFAULT_SURFACE_HEX.to_string()
}

/// Optional creator identity & visual defaults. Never fabricates fake names/handles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorBrandKit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_or_tagline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_or_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cta_text: Option<String>,
    #[serde(default = "default_primary_accent")]
    pub primary_accent_hex: String,
    #[serde(default = "default_secondary_text")]
    pub secondary_text_hex: String,
    #[serde(default = "default_surface_hex")]
    pub surface_hex: String,
    #[serde(default)]
    pub preferred_font_family: FontFamily,
    /// Local path inside Ugli's managed brand-assets folder (never serialized into portable `.uglistyle` exports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_asset_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_hook_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_outro_style: Option<String>,
}

impl Default for CreatorBrandKit {
    fn default() -> Self {
        Self {
            display_name: None,
            role_or_tagline: None,
            brand_name: None,
            handle_or_url: None,
            default_cta_text: None,
            primary_accent_hex: default_primary_accent(),
            secondary_text_hex: default_secondary_text(),
            surface_hex: default_surface_hex(),
            preferred_font_family: FontFamily::Sans,
            logo_asset_path: None,
            preferred_hook_style: None,
            preferred_outro_style: None,
        }
    }
}

impl CreatorBrandKit {
    pub fn validate_and_normalize(&mut self) -> Result<(), EditingDnaError> {
        self.display_name = sanitize_optional_text(
            "displayName",
            self.display_name.as_deref(),
            MAX_TEXT_FIELD_LEN,
        )?;
        self.role_or_tagline = sanitize_optional_text(
            "roleOrTagline",
            self.role_or_tagline.as_deref(),
            MAX_TEXT_FIELD_LEN,
        )?;
        self.brand_name =
            sanitize_optional_text("brandName", self.brand_name.as_deref(), MAX_TEXT_FIELD_LEN)?;
        self.handle_or_url = sanitize_optional_text(
            "handleOrUrl",
            self.handle_or_url.as_deref(),
            MAX_TEXT_FIELD_LEN,
        )?;
        self.default_cta_text = sanitize_optional_text(
            "defaultCtaText",
            self.default_cta_text.as_deref(),
            MAX_TEXT_FIELD_LEN,
        )?;
        self.primary_accent_hex =
            normalize_hex_color(&self.primary_accent_hex).ok_or_else(|| {
                EditingDnaError::invalid("primaryAccentHex", "must be a #RRGGBB hex color")
            })?;
        self.secondary_text_hex =
            normalize_hex_color(&self.secondary_text_hex).ok_or_else(|| {
                EditingDnaError::invalid("secondaryTextHex", "must be a #RRGGBB hex color")
            })?;
        self.surface_hex = normalize_hex_color(&self.surface_hex)
            .ok_or_else(|| EditingDnaError::invalid("surfaceHex", "must be a #RRGGBB hex color"))?;

        if let Some(ref hook) = self.preferred_hook_style {
            let clean = hook.trim().to_ascii_lowercase();
            if clean.is_empty() {
                self.preferred_hook_style = None;
            } else if matches!(clean.as_str(), "hook_title_card" | "minimal" | "none") {
                self.preferred_hook_style = Some(clean);
            } else {
                return Err(EditingDnaError::invalid(
                    "preferredHookStyle",
                    "must be one of hook_title_card | minimal | none",
                ));
            }
        }
        if let Some(ref outro) = self.preferred_outro_style {
            let clean = outro.trim().to_ascii_lowercase();
            if clean.is_empty() {
                self.preferred_outro_style = None;
            } else if matches!(
                clean.as_str(),
                "social_cta_endcard" | "freeze_hold" | "slate" | "none"
            ) {
                self.preferred_outro_style = Some(clean);
            } else {
                return Err(EditingDnaError::invalid(
                    "preferredOutroStyle",
                    "must be one of social_cta_endcard | freeze_hold | slate | none",
                ));
            }
        }
        Ok(())
    }

    pub fn is_unconfigured(&self) -> bool {
        self.display_name.is_none()
            && self.role_or_tagline.is_none()
            && self.brand_name.is_none()
            && self.handle_or_url.is_none()
            && self.default_cta_text.is_none()
            && self.logo_asset_path.is_none()
            && self.preferred_hook_style.is_none()
            && self.preferred_outro_style.is_none()
            && self
                .primary_accent_hex
                .eq_ignore_ascii_case(DEFAULT_PRIMARY_ACCENT_HEX)
            && self
                .secondary_text_hex
                .eq_ignore_ascii_case(DEFAULT_SECONDARY_TEXT_HEX)
            && self.surface_hex.eq_ignore_ascii_case(DEFAULT_SURFACE_HEX)
            && self.preferred_font_family == FontFamily::Sans
    }

    /// Return a privacy-safe portable copy with local filesystem logo paths stripped.
    pub fn sanitized_for_export(&self) -> Self {
        let mut copy = self.clone();
        copy.logo_asset_path = None;
        copy
    }
}

fn deserialize_patch_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

/// Partial update patch for `CreatorBrandKit` (missing fields are untouched, explicit `null` clears).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandKitPatch {
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub display_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub role_or_tagline: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub brand_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub handle_or_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub default_cta_text: Option<Option<String>>,
    #[serde(default)]
    pub primary_accent_hex: Option<String>,
    #[serde(default)]
    pub secondary_text_hex: Option<String>,
    #[serde(default)]
    pub surface_hex: Option<String>,
    #[serde(default)]
    pub preferred_font_family: Option<FontFamily>,
    #[serde(default)]
    pub clear_logo: bool,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub preferred_hook_style: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub preferred_outro_style: Option<Option<String>>,
}

impl BrandKitPatch {
    pub fn apply_to(&self, target: &mut CreatorBrandKit) -> Result<(), EditingDnaError> {
        let mut next = target.clone();
        if let Some(ref v) = self.display_name {
            next.display_name = v.clone();
        }
        if let Some(ref v) = self.role_or_tagline {
            next.role_or_tagline = v.clone();
        }
        if let Some(ref v) = self.brand_name {
            next.brand_name = v.clone();
        }
        if let Some(ref v) = self.handle_or_url {
            next.handle_or_url = v.clone();
        }
        if let Some(ref v) = self.default_cta_text {
            next.default_cta_text = v.clone();
        }
        if let Some(ref hex) = self.primary_accent_hex {
            next.primary_accent_hex = hex.clone();
        }
        if let Some(ref hex) = self.secondary_text_hex {
            next.secondary_text_hex = hex.clone();
        }
        if let Some(ref hex) = self.surface_hex {
            next.surface_hex = hex.clone();
        }
        if let Some(font) = self.preferred_font_family {
            next.preferred_font_family = font;
        }
        if self.clear_logo {
            next.logo_asset_path = None;
        }
        if let Some(ref v) = self.preferred_hook_style {
            next.preferred_hook_style = v.clone();
        }
        if let Some(ref v) = self.preferred_outro_style {
            next.preferred_outro_style = v.clone();
        }
        next.validate_and_normalize()?;
        *target = next;
        Ok(())
    }
}

/// Typed, machine-readable editing preferences (`Option<T>` per field for deterministic inheritance).
/// 100% backward-compatible with v1 `StyleMemoryStore` JSON payloads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredPreferences {
    // --- Pacing & Cuts ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_mode: Option<SilenceMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_pause_keep_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_cut_fillers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_cut_cadence_sec: Option<f32>,

    // --- Transitions ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_transitions: Option<Vec<TransitionKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_transition_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub j_cut_lead_in_ms: Option<u32>,

    // --- Camera & Zoom ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_auto_zooms: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom_scale_range: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_continuous_drift: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoid_face_zone: Option<bool>,

    // --- Captions ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_preset: Option<String>,
    #[serde(
        default,
        alias = "captionPosition",
        skip_serializing_if = "Option::is_none"
    )]
    pub preferred_caption_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_max_words: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_word_highlight: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_color_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_style: Option<String>,

    // --- Motion Graphics ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_placement: Option<MotionPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_behind_subject: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_outro_hold_ms: Option<u32>,

    // --- Color & Look ---
    #[serde(
        default,
        alias = "preferredFilterPreset",
        skip_serializing_if = "Option::is_none"
    )]
    pub preferred_color_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_intensity: Option<f32>,

    // --- Audio & Mix ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_polish_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_target_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_music_moods: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_music_gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_music_ducking_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_end_mode: Option<AudioEndMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfx_intensity: Option<SfxIntensity>,

    // --- Forward-compatible extension map ---
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

impl StructuredPreferences {
    pub fn is_empty(&self) -> bool {
        self.silence_mode.is_none()
            && self.min_pause_keep_ms.is_none()
            && self.auto_cut_fillers.is_none()
            && self.target_cut_cadence_sec.is_none()
            && self.preferred_transitions.is_none()
            && self.default_transition_ms.is_none()
            && self.j_cut_lead_in_ms.is_none()
            && self.enable_auto_zooms.is_none()
            && self.zoom_scale_range.is_none()
            && self.prefer_continuous_drift.is_none()
            && self.avoid_face_zone.is_none()
            && self.captions_enabled.is_none()
            && self.caption_preset.is_none()
            && self.preferred_caption_position.is_none()
            && self.caption_max_words.is_none()
            && self.active_word_highlight.is_none()
            && self.highlight_color_hex.is_none()
            && self.highlight_style.is_none()
            && self.default_placement.is_none()
            && self.prefer_behind_subject.is_none()
            && self.default_outro_hold_ms.is_none()
            && self.preferred_color_preset.is_none()
            && self.filter_intensity.is_none()
            && self.voice_polish_enabled.is_none()
            && self.voice_target_lufs.is_none()
            && self.music_enabled.is_none()
            && self.preferred_music_moods.is_none()
            && self.default_music_gain_db.is_none()
            && self.default_music_ducking_db.is_none()
            && self.music_end_mode.is_none()
            && self.sfx_intensity.is_none()
            && self.extra.is_empty()
    }

    pub fn validate(&self) -> Result<(), EditingDnaError> {
        if let Some(ms) = self.min_pause_keep_ms
            && !(100..=5_000).contains(&ms)
        {
            return Err(EditingDnaError::invalid(
                "minPauseKeepMs",
                "must be within 100..=5000 ms",
            ));
        }
        if let Some(sec) = self.target_cut_cadence_sec
            && (!sec.is_finite() || !(1.0..=60.0).contains(&sec))
        {
            return Err(EditingDnaError::invalid(
                "targetCutCadenceSec",
                "must be within 1.0..=60.0 seconds",
            ));
        }
        if let Some(ms) = self.default_transition_ms
            && !(MIN_TRANSITION_MS..=MAX_TRANSITION_MS).contains(&ms)
        {
            return Err(EditingDnaError::invalid(
                "defaultTransitionMs",
                format!("must be within {MIN_TRANSITION_MS}..={MAX_TRANSITION_MS} ms"),
            ));
        }
        if let Some(ms) = self.j_cut_lead_in_ms
            && ms > 2_000
        {
            return Err(EditingDnaError::invalid(
                "jCutLeadInMs",
                "must be within 0..=2000 ms",
            ));
        }
        if let Some([min_s, max_s]) = self.zoom_scale_range
            && (!min_s.is_finite()
                || !max_s.is_finite()
                || min_s < 1.0
                || max_s > 3.0
                || min_s > max_s)
        {
            return Err(EditingDnaError::invalid(
                "zoomScaleRange",
                "must satisfy 1.0 <= min <= max <= 3.0",
            ));
        }
        if let Some(ref preset) = self.caption_preset
            && !matches!(preset.as_str(), "clean" | "bold" | "boxed")
        {
            return Err(EditingDnaError::invalid(
                "captionPreset",
                "must be clean | bold | boxed",
            ));
        }
        if let Some(ref pos) = self.preferred_caption_position
            && !matches!(pos.as_str(), "bottom" | "top" | "center")
        {
            return Err(EditingDnaError::invalid(
                "preferredCaptionPosition",
                "must be bottom | top | center",
            ));
        }
        if let Some(words) = self.caption_max_words
            && !(2..=5).contains(&words)
        {
            return Err(EditingDnaError::invalid(
                "captionMaxWords",
                "must be within 2..=5",
            ));
        }
        if let Some(ref hex) = self.highlight_color_hex
            && !is_valid_hex_color(hex)
        {
            return Err(EditingDnaError::invalid(
                "highlightColorHex",
                "must be a #RRGGBB hex color",
            ));
        }
        if let Some(ref style) = self.highlight_style
            && !matches!(style.as_str(), "color" | "pill" | "scale_pop")
        {
            return Err(EditingDnaError::invalid(
                "highlightStyle",
                "must be color | pill | scale_pop",
            ));
        }
        if let Some(ms) = self.default_outro_hold_ms
            && ms > 10_000
        {
            return Err(EditingDnaError::invalid(
                "defaultOutroHoldMs",
                "must be within 0..=10000 ms",
            ));
        }
        if let Some(ref preset) = self.preferred_color_preset {
            let clean = sanitize_text("preferredColorPreset", preset, 64)?;
            if clean.is_empty() {
                return Err(EditingDnaError::invalid(
                    "preferredColorPreset",
                    "must be non-empty",
                ));
            }
        }
        if let Some(intensity) = self.filter_intensity
            && (!intensity.is_finite() || !(0.0..=1.0).contains(&intensity))
        {
            return Err(EditingDnaError::invalid(
                "filterIntensity",
                "must be within 0.0..=1.0",
            ));
        }
        if let Some(lufs) = self.voice_target_lufs
            && (!lufs.is_finite() || !(-24.0..=-10.0).contains(&lufs))
        {
            return Err(EditingDnaError::invalid(
                "voiceTargetLufs",
                "must be within -24.0..=-10.0 LUFS",
            ));
        }
        if let Some(ref moods) = self.preferred_music_moods {
            if moods.len() > 12 {
                return Err(EditingDnaError::invalid(
                    "preferredMusicMoods",
                    "must have at most 12 moods",
                ));
            }
            for mood in moods {
                let clean = sanitize_text("preferredMusicMoods", mood, 48)?;
                if clean.is_empty() {
                    return Err(EditingDnaError::invalid(
                        "preferredMusicMoods",
                        "mood tags must be non-empty",
                    ));
                }
            }
        }
        if let Some(gain) = self.default_music_gain_db
            && (!gain.is_finite() || !(MIN_TRACK_GAIN_DB..=MAX_TRACK_GAIN_DB).contains(&gain))
        {
            return Err(EditingDnaError::invalid(
                "defaultMusicGainDb",
                "must be within -60.0..=18.0 dB",
            ));
        }
        if let Some(duck) = self.default_music_ducking_db
            && (!duck.is_finite() || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&duck))
        {
            return Err(EditingDnaError::invalid(
                "defaultMusicDuckingDb",
                "must be within -30.0..=0.0 dB",
            ));
        }
        if self.extra.len() > 32 {
            return Err(EditingDnaError::invalid(
                "extra",
                "must contain at most 32 keys",
            ));
        }
        Ok(())
    }

    /// Merge non-`None` fields from `other` into `self` (child overrides parent).
    pub fn merge_from(&mut self, other: &StructuredPreferences) {
        self.merge_with_provenance(other, None, None);
    }

    /// Merge non-`None` fields from `other` while recording winning provenance per key.
    pub fn merge_with_provenance(
        &mut self,
        other: &StructuredPreferences,
        source_label: Option<&str>,
        mut provenance: Option<&mut BTreeMap<String, String>>,
    ) {
        macro_rules! apply_opt {
            ($field:ident, $key:expr) => {
                if other.$field.is_some() {
                    self.$field = other.$field.clone();
                    if let (Some(src), Some(map)) = (source_label, provenance.as_deref_mut()) {
                        map.insert($key.to_string(), src.to_string());
                    }
                }
            };
        }

        apply_opt!(silence_mode, "silence_mode");
        apply_opt!(min_pause_keep_ms, "min_pause_keep_ms");
        apply_opt!(auto_cut_fillers, "auto_cut_fillers");
        apply_opt!(target_cut_cadence_sec, "target_cut_cadence_sec");
        apply_opt!(preferred_transitions, "preferred_transitions");
        apply_opt!(default_transition_ms, "default_transition_ms");
        apply_opt!(j_cut_lead_in_ms, "j_cut_lead_in_ms");
        apply_opt!(enable_auto_zooms, "enable_auto_zooms");
        apply_opt!(zoom_scale_range, "zoom_scale_range");
        apply_opt!(prefer_continuous_drift, "prefer_continuous_drift");
        apply_opt!(avoid_face_zone, "avoid_face_zone");
        apply_opt!(captions_enabled, "captions_enabled");
        apply_opt!(caption_preset, "caption_preset");
        apply_opt!(preferred_caption_position, "preferred_caption_position");
        apply_opt!(caption_max_words, "caption_max_words");
        apply_opt!(active_word_highlight, "active_word_highlight");
        apply_opt!(highlight_color_hex, "highlight_color_hex");
        apply_opt!(highlight_style, "highlight_style");
        apply_opt!(default_placement, "default_placement");
        apply_opt!(prefer_behind_subject, "prefer_behind_subject");
        apply_opt!(default_outro_hold_ms, "default_outro_hold_ms");
        apply_opt!(preferred_color_preset, "preferred_color_preset");
        apply_opt!(filter_intensity, "filter_intensity");
        apply_opt!(voice_polish_enabled, "voice_polish_enabled");
        apply_opt!(voice_target_lufs, "voice_target_lufs");
        apply_opt!(music_enabled, "music_enabled");
        apply_opt!(preferred_music_moods, "preferred_music_moods");
        apply_opt!(default_music_gain_db, "default_music_gain_db");
        apply_opt!(default_music_ducking_db, "default_music_ducking_db");
        apply_opt!(music_end_mode, "music_end_mode");
        apply_opt!(sfx_intensity, "sfx_intensity");

        for (k, v) in &other.extra {
            self.extra.insert(k.clone(), v.clone());
            if let (Some(src), Some(map)) = (source_label, provenance.as_deref_mut()) {
                map.insert(format!("extra.{k}"), src.to_string());
            }
        }
    }

    /// Return the deterministic list of canonical preference keys currently set on this struct.
    pub fn set_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        macro_rules! push_if {
            ($field:ident, $key:expr) => {
                if self.$field.is_some() {
                    keys.push($key.to_string());
                }
            };
        }
        push_if!(silence_mode, "silence_mode");
        push_if!(min_pause_keep_ms, "min_pause_keep_ms");
        push_if!(auto_cut_fillers, "auto_cut_fillers");
        push_if!(target_cut_cadence_sec, "target_cut_cadence_sec");
        push_if!(preferred_transitions, "preferred_transitions");
        push_if!(default_transition_ms, "default_transition_ms");
        push_if!(j_cut_lead_in_ms, "j_cut_lead_in_ms");
        push_if!(enable_auto_zooms, "enable_auto_zooms");
        push_if!(zoom_scale_range, "zoom_scale_range");
        push_if!(prefer_continuous_drift, "prefer_continuous_drift");
        push_if!(avoid_face_zone, "avoid_face_zone");
        push_if!(captions_enabled, "captions_enabled");
        push_if!(caption_preset, "caption_preset");
        push_if!(preferred_caption_position, "preferred_caption_position");
        push_if!(caption_max_words, "caption_max_words");
        push_if!(active_word_highlight, "active_word_highlight");
        push_if!(highlight_color_hex, "highlight_color_hex");
        push_if!(highlight_style, "highlight_style");
        push_if!(default_placement, "default_placement");
        push_if!(prefer_behind_subject, "prefer_behind_subject");
        push_if!(default_outro_hold_ms, "default_outro_hold_ms");
        push_if!(preferred_color_preset, "preferred_color_preset");
        push_if!(filter_intensity, "filter_intensity");
        push_if!(voice_polish_enabled, "voice_polish_enabled");
        push_if!(voice_target_lufs, "voice_target_lufs");
        push_if!(music_enabled, "music_enabled");
        push_if!(preferred_music_moods, "preferred_music_moods");
        push_if!(default_music_gain_db, "default_music_gain_db");
        push_if!(default_music_ducking_db, "default_music_ducking_db");
        push_if!(music_end_mode, "music_end_mode");
        push_if!(sfx_intensity, "sfx_intensity");
        for k in self.extra.keys() {
            keys.push(format!("extra.{k}"));
        }
        keys
    }

    pub fn overlaps_keys(&self, other: &StructuredPreferences) -> bool {
        let mine = self.set_keys();
        if mine.is_empty() {
            return false;
        }
        let theirs = other.set_keys();
        mine.iter().any(|k| theirs.contains(k))
    }

    /// Return a `StructuredPreferences` containing only the fields that are `Some` in `self`
    /// and differ from `previous`.
    pub fn changed_fields_from(&self, previous: &StructuredPreferences) -> StructuredPreferences {
        let mut diff = StructuredPreferences::default();
        macro_rules! diff_field {
            ($field:ident) => {
                if self.$field.is_some() && self.$field != previous.$field {
                    diff.$field = self.$field.clone();
                }
            };
        }
        diff_field!(silence_mode);
        diff_field!(min_pause_keep_ms);
        diff_field!(auto_cut_fillers);
        diff_field!(target_cut_cadence_sec);
        diff_field!(preferred_transitions);
        diff_field!(default_transition_ms);
        diff_field!(j_cut_lead_in_ms);
        diff_field!(enable_auto_zooms);
        diff_field!(zoom_scale_range);
        diff_field!(prefer_continuous_drift);
        diff_field!(avoid_face_zone);
        diff_field!(captions_enabled);
        diff_field!(caption_preset);
        diff_field!(preferred_caption_position);
        diff_field!(caption_max_words);
        diff_field!(active_word_highlight);
        diff_field!(highlight_color_hex);
        diff_field!(highlight_style);
        diff_field!(default_placement);
        diff_field!(prefer_behind_subject);
        diff_field!(default_outro_hold_ms);
        diff_field!(preferred_color_preset);
        diff_field!(filter_intensity);
        diff_field!(voice_polish_enabled);
        diff_field!(voice_target_lufs);
        diff_field!(music_enabled);
        diff_field!(preferred_music_moods);
        diff_field!(default_music_gain_db);
        diff_field!(default_music_ducking_db);
        diff_field!(music_end_mode);
        diff_field!(sfx_intensity);
        for (k, v) in &self.extra {
            if previous.extra.get(k) != Some(v) {
                diff.extra.insert(k.clone(), v.clone());
            }
        }
        diff
    }
}

/// Free-form pinned creator rule attached to a playbook for nuances beyond structured fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedRule {
    pub id: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

impl PinnedRule {
    pub fn new(text: impl Into<String>) -> Result<Self, EditingDnaError> {
        let clean = sanitize_text("pinnedNote", &text.into(), MAX_NOTE_LEN)?;
        if clean.is_empty() {
            return Err(EditingDnaError::invalid("pinnedNote", "must be non-empty"));
        }
        Ok(Self {
            id: format!("pin-{}", Uuid::now_v7()),
            text: clean,
            created_at: Utc::now(),
        })
    }
}

/// Context-scoped editing playbook (`global_default`, built-in format playbooks, or custom/imported).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StylePlaybook {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub is_builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_playbook_id: Option<String>,
    #[serde(default)]
    pub preferences: StructuredPreferences,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_notes: Vec<PinnedRule>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl StylePlaybook {
    pub fn validate(&self) -> Result<(), EditingDnaError> {
        if !is_valid_slug(&self.id) {
            return Err(EditingDnaError::invalid(
                "playbook.id",
                "must be 2..=64 lowercase alphanumeric, `-`, or `_` chars",
            ));
        }
        let name = sanitize_text("playbook.name", &self.name, 80)?;
        if name.is_empty() {
            return Err(EditingDnaError::invalid(
                "playbook.name",
                "must be non-empty",
            ));
        }
        sanitize_text("playbook.description", &self.description, MAX_NOTE_LEN)?;
        if self.parent_playbook_id.as_deref() == Some(self.id.as_str()) {
            return Err(EditingDnaError::invalid(
                "playbook.parentPlaybookId",
                "playbook cannot inherit from itself",
            ));
        }
        if let Some(ref parent) = self.parent_playbook_id
            && !is_valid_slug(parent)
        {
            return Err(EditingDnaError::invalid(
                "playbook.parentPlaybookId",
                "invalid parent playbook slug",
            ));
        }
        self.preferences.validate()?;
        if self.pinned_notes.len() > MAX_PINNED_NOTES_PER_PLAYBOOK {
            return Err(EditingDnaError::invalid(
                "playbook.pinnedNotes",
                format!("at most {MAX_PINNED_NOTES_PER_PLAYBOOK} pinned notes per playbook"),
            ));
        }
        for note in &self.pinned_notes {
            let clean = sanitize_text("playbook.pinnedNotes", &note.text, MAX_NOTE_LEN)?;
            if clean.is_empty() {
                return Err(EditingDnaError::invalid(
                    "playbook.pinnedNotes",
                    "pinned note text must be non-empty",
                ));
            }
        }
        Ok(())
    }
}

/// Optional per-project override persisted inside `.ugli`'s `project.json` (`#[serde(default)]`).
/// Highest precedence in `resolve_effective_style`; never leaks globally.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStyleOverride {
    /// Explicit playbook ID override (overrides auto-matching when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook_id: Option<String>,
    /// "Just for this video": suppresses passive learning/signal emission for this project.
    #[serde(default)]
    pub exclude_from_learning: bool,
    /// Per-field overrides applied on top of Global -> Playbook -> Active Rules.
    #[serde(default)]
    pub preferences: StructuredPreferences,
    /// Optional project-specific free-form notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl ProjectStyleOverride {
    pub fn is_empty(&self) -> bool {
        self.playbook_id.is_none()
            && !self.exclude_from_learning
            && self.preferences.is_empty()
            && self.notes.is_empty()
    }

    pub fn validate(&self) -> Result<(), EditingDnaError> {
        if let Some(ref pid) = self.playbook_id
            && !is_valid_slug(pid)
        {
            return Err(EditingDnaError::invalid(
                "projectStyleOverride.playbookId",
                "invalid playbook slug",
            ));
        }
        self.preferences.validate()?;
        if self.notes.len() > MAX_PINNED_NOTES_PER_PLAYBOOK {
            return Err(EditingDnaError::invalid(
                "projectStyleOverride.notes",
                "too many project override notes",
            ));
        }
        for note in &self.notes {
            let clean = sanitize_text("projectStyleOverride.notes", note, MAX_NOTE_LEN)?;
            if clean.is_empty() {
                return Err(EditingDnaError::invalid(
                    "projectStyleOverride.notes",
                    "project override note must be non-empty",
                ));
            }
        }
        Ok(())
    }
}

/// Runtime context describing a project so Rust can deterministically auto-match its context playbook.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStyleContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub canvas: ProjectCanvas,
    #[serde(default)]
    pub is_portrait: bool,
    #[serde(default)]
    pub modality: SourceModality,
    #[serde(default)]
    pub has_screen_capture: bool,
    #[serde(default)]
    pub has_camera: bool,
    #[serde(default)]
    pub has_mouse_telemetry: bool,
}

impl ProjectStyleContext {
    /// Derive `ProjectStyleContext` deterministically from an Ugli `Project`.
    pub fn from_project(project: &Project, has_mouse_telemetry: bool) -> Self {
        let is_portrait = project.is_portrait_9x16();
        let mut has_screen = false;
        let mut has_camera = false;

        for edits in &project.recording_layouts {
            let layouts = edits
                .default_layout
                .iter()
                .chain(edits.sections.iter().map(|s| &s.layout));
            for layout in layouts {
                let scene = if is_portrait {
                    &layout.portrait
                } else {
                    &layout.landscape
                };
                if scene.screen.visible {
                    has_screen = true;
                }
                if scene.camera.visible {
                    has_camera = true;
                }
            }
        }

        // Fallback when no dual-layer recording layout is present: infer from sources & cursor/zooms.
        if !has_screen && !has_camera && !project.sources().is_empty() {
            if has_mouse_telemetry || project.cursor_style.enabled {
                has_screen = true;
            } else {
                has_camera = true;
            }
        }

        let modality = match (has_screen, has_camera, has_mouse_telemetry) {
            (true, false, true) => SourceModality::ScreenTutorial,
            (true, true, _) => SourceModality::CameraAndScreen,
            (true, false, false) => SourceModality::ScreenOnly,
            (false, true, _) => SourceModality::TalkingHead,
            (false, false, _) => SourceModality::Unknown,
        };

        Self {
            project_id: Some(project.id.as_uuid()),
            canvas: project.canvas,
            is_portrait,
            modality,
            has_screen_capture: has_screen,
            has_camera,
            has_mouse_telemetry,
        }
    }
}

/// A single learned, pinned, extracted, or imported rule with provenance, confidence & audit trail.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedRule {
    pub id: String,
    pub scope_playbook_id: String,
    /// Canonical preference key (e.g. `default_music_gain_db`, `caption_max_words`, or `note:<slug>`).
    pub preference_key: String,
    /// Plain-English summary shown transparently in Studio and MCP.
    pub summary: String,
    #[serde(default)]
    pub preferences: StructuredPreferences,
    pub origin: RuleOrigin,
    /// Confidence in `0.0..=1.0` (`Pinned` rules always carry `1.0`).
    pub confidence: f32,
    #[serde(default = "default_one_u32")]
    pub evidence_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distinct_project_ids: Vec<Uuid>,
    pub last_observed_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub status: RuleStatus,
    /// Audit link pointing to the newer rule ID that deterministically superseded this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// True when the creator clicked "Never ask" for this preference key in this scope.
    #[serde(default)]
    pub dismissed_never_ask: bool,
    /// Optional snooze timestamp when the creator clicked "Not now".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_until: Option<DateTime<Utc>>,
}

fn default_one_u32() -> u32 {
    1
}

/// Raw weighted editing observation recorded locally when learning is enabled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedSignal {
    pub id: String,
    pub kind: FeedbackSignalKind,
    pub scope_playbook_id: String,
    pub preference_key: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default = "default_signal_weight")]
    pub weight: f32,
    /// Optional numeric metric for low-variance consistency checks (e.g. `-21.0` dB, `1.35` scale).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numeric_value: Option<f64>,
    /// Optional discrete categorical value for consistency checks (e.g. `"bold"`, `"musical_sting"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categorical_value: Option<String>,
    #[serde(default)]
    pub preferences: StructuredPreferences,
    pub observed_at: DateTime<Utc>,
}

fn default_signal_weight() -> f32 {
    1.0
}

/// Canonical cross-project Editing DNA v2 store persisted locally on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalEditingDna {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Explicit local learning opt-in switch.
    #[serde(default)]
    pub learning_enabled: bool,
    /// Optional opt-in to auto-promote very high-confidence (`>= 0.90` across `>= 3` projects) rules.
    #[serde(default)]
    pub auto_promote_high_confidence: bool,
    #[serde(default)]
    pub brand_kit: CreatorBrandKit,
    #[serde(default = "builtin_playbooks")]
    pub playbooks: Vec<StylePlaybook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<LearnedRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<ObservedSignal>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

fn default_schema_version() -> u32 {
    EDITING_DNA_SCHEMA_VERSION
}

impl Default for GlobalEditingDna {
    fn default() -> Self {
        Self {
            schema_version: EDITING_DNA_SCHEMA_VERSION,
            learning_enabled: false,
            auto_promote_high_confidence: false,
            brand_kit: CreatorBrandKit::default(),
            playbooks: builtin_playbooks(),
            rules: Vec::new(),
            signals: Vec::new(),
            updated_at: Utc::now(),
        }
    }
}

impl GlobalEditingDna {
    /// Ensure all 5 built-in playbooks exist without overwriting customized preferences.
    pub fn ensure_builtin_playbooks(&mut self) {
        let builtins = builtin_playbooks();
        for builtin in builtins {
            if !self.playbooks.iter().any(|p| p.id == builtin.id) {
                self.playbooks.push(builtin);
            }
        }
    }

    pub fn playbook(&self, id: &str) -> Option<&StylePlaybook> {
        self.playbooks.iter().find(|p| p.id == id)
    }

    pub fn playbook_mut(&mut self, id: &str) -> Option<&mut StylePlaybook> {
        self.playbooks.iter_mut().find(|p| p.id == id)
    }

    pub fn active_rules(&self) -> Vec<&LearnedRule> {
        self.rules
            .iter()
            .filter(|r| r.status == RuleStatus::Active)
            .collect()
    }

    pub fn pending_suggestions(&self) -> Vec<&LearnedRule> {
        self.rules
            .iter()
            .filter(|r| r.status == RuleStatus::PendingSuggestion)
            .collect()
    }

    pub fn validate(&mut self) -> Result<(), EditingDnaError> {
        if self.schema_version > EDITING_DNA_SCHEMA_VERSION {
            return Err(EditingDnaError::NewerSchema {
                version: self.schema_version,
            });
        }
        self.brand_kit.validate_and_normalize()?;
        self.ensure_builtin_playbooks();
        let custom_count = self.playbooks.iter().filter(|p| !p.is_builtin).count();
        if custom_count > MAX_CUSTOM_PLAYBOOKS {
            return Err(EditingDnaError::invalid(
                "playbooks",
                format!("at most {MAX_CUSTOM_PLAYBOOKS} custom playbooks allowed"),
            ));
        }
        for pb in &self.playbooks {
            pb.validate()?;
        }
        for rule in &self.rules {
            rule.preferences.validate()?;
        }
        Ok(())
    }
}

/// Deterministic built-in context playbooks. Start with empty overrides so out-of-the-box behavior
/// has zero surprise overrides until configured or learned.
pub fn builtin_playbooks() -> Vec<StylePlaybook> {
    let now = Utc::now();
    vec![
        StylePlaybook {
            id: GLOBAL_DEFAULT_PLAYBOOK_ID.into(),
            name: "Global Default".into(),
            description: "Baseline editing preferences shared across every Ugli project.".into(),
            is_builtin: true,
            parent_playbook_id: None,
            preferences: StructuredPreferences::default(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        },
        StylePlaybook {
            id: PLAYBOOK_REELS_9X16_ID.into(),
            name: "Reels 9:16".into(),
            description: "Vertical 9:16 short-form Reels, Shorts, and TikTok videos.".into(),
            is_builtin: true,
            parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.into()),
            preferences: StructuredPreferences::default(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        },
        StylePlaybook {
            id: PLAYBOOK_DEMO_16X9_ID.into(),
            name: "Demo 16:9".into(),
            description: "Landscape 16:9 product demos (screen capture or camera + screen).".into(),
            is_builtin: true,
            parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.into()),
            preferences: StructuredPreferences::default(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        },
        StylePlaybook {
            id: PLAYBOOK_TALKING_HEAD_16X9_ID.into(),
            name: "Talking Head 16:9".into(),
            description: "Landscape 16:9 camera-only talking-head videos.".into(),
            is_builtin: true,
            parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.into()),
            preferences: StructuredPreferences::default(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        },
        StylePlaybook {
            id: PLAYBOOK_SCREEN_TUTORIAL_ID.into(),
            name: "Screen Tutorial".into(),
            description: "Screen-capture dominant tutorials with mouse click telemetry.".into(),
            is_builtin: true,
            parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.into()),
            preferences: StructuredPreferences::default(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        },
    ]
}

/// Fully resolved editing style computed by `resolve_effective_style(global_dna, context, override)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveEditingStyle {
    pub brand_kit: CreatorBrandKit,
    pub matched_playbook_id: String,
    pub matched_playbook_name: String,
    /// True when matched automatically from canvas + modality; false when explicitly overridden.
    pub auto_matched: bool,
    /// Ordered resolution hierarchy applied from lowest to highest precedence.
    pub inheritance_chain: Vec<String>,
    pub exclude_from_learning: bool,
    pub preferences: StructuredPreferences,
    /// Transparent provenance map: canonical preference key -> winning layer/rule identifier.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub field_sources: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_rule_summaries: Vec<String>,
    pub pending_suggestion_count: usize,
}
