//! `EditingDna`-backed Creative Style Packs & portable `.ugli-style.json` brand kits (`CRE-10` & `POC 10`).
//!
//! Extends Ugli's `EditingDna` v2 (`core/src/memory/model.rs`) with 8 built-in short-form
//! `CreativeStylePack` manifests (`docs/ugli-lite/23-typography-captions-and-creative-catalog.md` §5.1
//! and `docs/ugli-lite/assets/ugli-lite-ui-mockup.html`) plus user-saved `.ugli-style.json` packs
//! under `<app_data_dir>/styles/<slug>.ugli-style.json`, applied atomically in a single Undo step
//! with full transactional rollback on validation failure.

use super::schema::{
    CreativeAssetRecord, CreativeAssetType, CreativeTypeMeta, InstallStatus, RendererTier,
};
use crate::{
    audio::library::AudioClipKind,
    captions::viral::{
        apply_viral_preset_defaults, canonical_viral_caption_preset, find_viral_caption_preset,
    },
    memory::{
        BrandKitPatch, EditingDnaError, FontFamily, MotionPlacement, PLAYBOOK_REELS_9X16_ID,
        ProjectStyleOverride, SfxIntensity, SilenceMode, StructuredPreferences, StylePlaybook,
        is_valid_hex_color,
        model::{is_valid_slug, sanitize_text},
        normalize_hex_color, slugify_name,
    },
    model::{
        audio_mix::{MAX_DUCKING_DB, MIN_DUCKING_DB, VoiceEnhanceMode},
        color::{ColorGradeScope, builtin_filter_presets},
        graphic::{GraphicParameterType, GraphicRenderState},
        timed_text::{TextFamily, builtin_text_templates},
        transition::TransitionKind,
    },
    project::Document,
    render::timed_text::builtin_text_animation_presets,
    settings::paths::OsPaths,
    typography::find_bundled_font,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const UGLI_STYLE_PACK_SCHEMA_VERSION: u32 = 1;
pub const MAX_STYLE_PACK_JSON_BYTES: usize = 262_144;

fn default_style_pack_schema_version() -> u32 {
    UGLI_STYLE_PACK_SCHEMA_VERSION
}

fn default_code_font_id() -> String {
    "font.jetbrains_mono".into()
}

fn default_caption_y_norm() -> f64 {
    0.77
}

fn default_voice_target_lufs() -> f64 {
    -14.0
}

fn default_voice_wet_dry_mix() -> f64 {
    0.75
}

fn default_zoom_punch_scale() -> f64 {
    1.08
}

fn default_bpm_range() -> [u16; 2] {
    [96, 120]
}

fn default_max_sfx_interval_sec() -> f64 {
    2.5
}

/// Complete, machine-validated short-form Creative Style Pack manifest (`schemaVersion: 1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreativeStylePack {
    #[serde(default = "default_style_pack_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    #[serde(default)]
    pub is_builtin: bool,
    #[serde(default)]
    pub tags_csv: String,

    // --- Typography & Viral Captions ---
    pub primary_font_id: String,
    pub secondary_font_id: String,
    #[serde(default = "default_code_font_id")]
    pub code_font_id: String,
    pub caption_font_id: String,
    pub caption_preset_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_caption_preset_id: Option<String>,
    #[serde(default = "default_caption_y_norm")]
    pub caption_y_norm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_max_words: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_template_id: Option<String>,

    // --- Obsidian / Brand Palette ---
    pub surface_hex: String,
    pub primary_accent_hex: String,
    pub secondary_text_hex: String,
    pub dot_hex: String,

    // --- Animations, SFX, Music & Studio Voice DNA ---
    #[serde(default)]
    pub preferred_text_animations: Vec<String>,
    #[serde(default)]
    pub preferred_sfx_categories: Vec<String>,
    #[serde(default = "default_max_sfx_interval_sec")]
    pub max_sfx_interval_sec: f64,
    #[serde(default = "default_bpm_range")]
    pub preferred_bpm_range: [u16; 2],
    pub music_ducking_db: f64,
    #[serde(default)]
    pub music_crossfade_ms: u32,
    #[serde(default = "default_voice_target_lufs")]
    pub voice_target_lufs: f64,
    #[serde(default)]
    pub voice_enhance_mode: VoiceEnhanceMode,
    #[serde(default = "default_voice_wet_dry_mix")]
    pub voice_wet_dry_mix: f64,

    // --- Pacing, Zoom & Look DNA ---
    #[serde(default = "default_zoom_punch_scale")]
    pub zoom_punch_scale: f64,
    #[serde(default)]
    pub j_cut_lead_in_ms: u32,
    #[serde(default)]
    pub min_pause_keep_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_color_preset: Option<String>,
    /// Portable single-segment custom brand `.ttf`/`.otf`/`.woff2` filenames (never absolute host paths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_font_files: Vec<String>,
}

/// Summary receipt returned after atomically applying a `CreativeStylePack` to a `Document`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedStylePackSummary {
    pub style_pack_id: String,
    pub slug: String,
    pub name: String,
    pub playbook_id: String,
    pub caption_preset_id: String,
    pub caption_font_id: String,
    pub primary_font_id: String,
    pub primary_accent_hex: String,
    pub music_ducking_db: f64,
    pub voice_target_lufs: f64,
    pub voice_enhance_mode: VoiceEnhanceMode,
    pub updated_timed_texts: usize,
    pub updated_graphic_assets: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated_graphic_ids: Vec<String>,
    pub updated_music_items: usize,
    pub updated_color_grades: usize,
}

pub const BUILTIN_STYLE_PACK_SLUGS: &[&str] = &[
    "tech_creator",
    "minimal_pro",
    "high_energy_viral",
    "cinematic_story",
    "educational_explainer",
    "podcast_clip",
    "editorial_lifestyle",
    "product_demo",
];

pub fn is_builtin_style_pack_slug(slug: &str) -> bool {
    let clean = normalize_pack_lookup_slug(slug);
    BUILTIN_STYLE_PACK_SLUGS.contains(&clean.as_str())
}

fn normalize_pack_lookup_slug(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let stripped = trimmed
        .strip_prefix("style.custom.")
        .or_else(|| trimmed.strip_prefix("style."))
        .or_else(|| trimmed.strip_prefix("style_"))
        .unwrap_or(&trimmed);
    stripped.replace(['-', ' '], "_")
}

fn is_valid_font_reference(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(bundled) = find_bundled_font(trimmed) {
        return Some(bundled.id.to_string());
    }
    if let Some(custom_slug) = trimmed.strip_prefix("font.custom.")
        && is_valid_slug(custom_slug)
    {
        return Some(format!("font.custom.{custom_slug}"));
    }
    None
}

fn is_safe_font_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 120
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("woff2")
        })
}

impl CreativeStylePack {
    /// Canonical `EditingDna` playbook slug (`[a-z0-9_-]`, e.g. `"style_tech_creator"`).
    pub fn playbook_slug(&self) -> String {
        format!("style_{}", self.slug)
    }

    pub fn validate_and_normalize(&mut self) -> Result<(), EditingDnaError> {
        if self.schema_version == 0 || self.schema_version > UGLI_STYLE_PACK_SCHEMA_VERSION {
            return Err(EditingDnaError::NewerSchema {
                version: self.schema_version,
            });
        }
        self.slug = self.slug.trim().to_ascii_lowercase();
        if !is_valid_slug(&self.slug) {
            return Err(EditingDnaError::invalid(
                "slug",
                "must be 2..=64 lowercase alphanumeric, `-`, or `_` chars",
            ));
        }
        if self.is_builtin {
            self.id = format!("style.{}", self.slug);
        } else {
            if is_builtin_style_pack_slug(&self.slug) {
                return Err(EditingDnaError::invalid(
                    "slug",
                    format!("`{}` is a protected built-in Style Pack slug", self.slug),
                ));
            }
            self.id = format!("style.custom.{}", self.slug);
        }

        self.name = sanitize_text("name", &self.name, 80)?;
        if self.name.is_empty() {
            return Err(EditingDnaError::invalid("name", "must be non-empty"));
        }
        self.description = sanitize_text("description", &self.description, 280)?;
        self.category = sanitize_text("category", &self.category, 48)?;
        if self.category.is_empty() {
            self.category = "custom".into();
        }
        self.tags_csv = sanitize_text("tagsCsv", &self.tags_csv, 240)?;

        self.primary_font_id = is_valid_font_reference(&self.primary_font_id).ok_or_else(|| {
            EditingDnaError::invalid(
                "primaryFontId",
                format!(
                    "unknown font `{}` (must be a bundled OFL-1.1 font or `font.custom.<slug>`)",
                    self.primary_font_id
                ),
            )
        })?;
        self.secondary_font_id =
            is_valid_font_reference(&self.secondary_font_id).ok_or_else(|| {
                EditingDnaError::invalid(
                    "secondaryFontId",
                    format!("unknown font `{}`", self.secondary_font_id),
                )
            })?;
        self.code_font_id = is_valid_font_reference(&self.code_font_id).ok_or_else(|| {
            EditingDnaError::invalid(
                "codeFontId",
                format!("unknown font `{}`", self.code_font_id),
            )
        })?;
        self.caption_font_id = is_valid_font_reference(&self.caption_font_id).ok_or_else(|| {
            EditingDnaError::invalid(
                "captionFontId",
                format!("unknown font `{}`", self.caption_font_id),
            )
        })?;

        self.caption_preset_id = canonical_viral_caption_preset(&self.caption_preset_id)
            .map(str::to_string)
            .ok_or_else(|| {
                EditingDnaError::invalid(
                    "captionPresetId",
                    format!("unknown viral caption preset `{}`", self.caption_preset_id),
                )
            })?;
        if let Some(ref sec) = self.secondary_caption_preset_id {
            let trimmed = sec.trim();
            if trimmed.is_empty() {
                self.secondary_caption_preset_id = None;
            } else {
                let canon = canonical_viral_caption_preset(trimmed).ok_or_else(|| {
                    EditingDnaError::invalid(
                        "secondaryCaptionPresetId",
                        format!("unknown viral caption preset `{trimmed}`"),
                    )
                })?;
                self.secondary_caption_preset_id = Some(canon.to_string());
            }
        }

        if !self.caption_y_norm.is_finite() || !(0.05..=0.95).contains(&self.caption_y_norm) {
            return Err(EditingDnaError::invalid(
                "captionYNorm",
                "must be within 0.05..=0.95",
            ));
        }
        if let Some(words) = self.caption_max_words
            && !(1..=8).contains(&words)
        {
            return Err(EditingDnaError::invalid(
                "captionMaxWords",
                "must be within 1..=8",
            ));
        }

        if let Some(ref tpl_id) = self.text_template_id {
            let clean = tpl_id.trim();
            if clean.is_empty() {
                self.text_template_id = None;
            } else if !builtin_text_templates().iter().any(|t| t.id == clean) {
                return Err(EditingDnaError::invalid(
                    "textTemplateId",
                    format!("unknown built-in text template `{clean}`"),
                ));
            } else {
                self.text_template_id = Some(clean.to_string());
            }
        }

        self.surface_hex = normalize_hex_color(&self.surface_hex)
            .ok_or_else(|| EditingDnaError::invalid("surfaceHex", "must be a #RRGGBB hex color"))?;
        self.primary_accent_hex =
            normalize_hex_color(&self.primary_accent_hex).ok_or_else(|| {
                EditingDnaError::invalid("primaryAccentHex", "must be a #RRGGBB hex color")
            })?;
        self.secondary_text_hex =
            normalize_hex_color(&self.secondary_text_hex).ok_or_else(|| {
                EditingDnaError::invalid("secondaryTextHex", "must be a #RRGGBB hex color")
            })?;
        self.dot_hex = normalize_hex_color(&self.dot_hex)
            .ok_or_else(|| EditingDnaError::invalid("dotHex", "must be a #RRGGBB hex color"))?;

        let known_anims = builtin_text_animation_presets();
        let mut normalized_anims = Vec::with_capacity(self.preferred_text_animations.len());
        for raw_anim in &self.preferred_text_animations {
            let trimmed = raw_anim.trim();
            let candidate = if trimmed.starts_with("anim.") {
                trimmed.to_string()
            } else {
                format!("anim.{trimmed}")
            };
            if !known_anims.iter().any(|a| a.id == candidate) {
                return Err(EditingDnaError::invalid(
                    "preferredTextAnimations",
                    format!("unknown text animation preset `{raw_anim}`"),
                ));
            }
            normalized_anims.push(candidate);
        }
        if normalized_anims.len() > 12 {
            return Err(EditingDnaError::invalid(
                "preferredTextAnimations",
                "at most 12 preferred text animations allowed",
            ));
        }
        self.preferred_text_animations = normalized_anims;

        if self.preferred_sfx_categories.len() > 16 {
            return Err(EditingDnaError::invalid(
                "preferredSfxCategories",
                "at most 16 preferred SFX categories allowed",
            ));
        }
        let mut clean_sfx_cats = Vec::with_capacity(self.preferred_sfx_categories.len());
        for cat in &self.preferred_sfx_categories {
            let clean = sanitize_text("preferredSfxCategories", cat, 48)?;
            if clean.is_empty() {
                return Err(EditingDnaError::invalid(
                    "preferredSfxCategories",
                    "SFX category entry must be non-empty",
                ));
            }
            clean_sfx_cats.push(clean.to_ascii_lowercase());
        }
        self.preferred_sfx_categories = clean_sfx_cats;

        if !self.max_sfx_interval_sec.is_finite()
            || !(0.5..=60.0).contains(&self.max_sfx_interval_sec)
        {
            return Err(EditingDnaError::invalid(
                "maxSfxIntervalSec",
                "must be within 0.5..=60.0 seconds",
            ));
        }
        let [bpm_lo, bpm_hi] = self.preferred_bpm_range;
        if !(40..=220).contains(&bpm_lo) || !(40..=220).contains(&bpm_hi) || bpm_lo > bpm_hi {
            return Err(EditingDnaError::invalid(
                "preferredBpmRange",
                "must satisfy 40 <= min <= max <= 220 BPM",
            ));
        }
        if !self.music_ducking_db.is_finite()
            || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&self.music_ducking_db)
        {
            return Err(EditingDnaError::invalid(
                "musicDuckingDb",
                "must be within -30.0..=0.0 dB",
            ));
        }
        if self.music_crossfade_ms > 3_000 {
            return Err(EditingDnaError::invalid(
                "musicCrossfadeMs",
                "must be within 0..=3000 ms",
            ));
        }
        if !self.voice_target_lufs.is_finite() || !(-24.0..=-10.0).contains(&self.voice_target_lufs)
        {
            return Err(EditingDnaError::invalid(
                "voiceTargetLufs",
                "must be within -24.0..=-10.0 LUFS",
            ));
        }
        if !self.voice_wet_dry_mix.is_finite() || !(0.0..=1.0).contains(&self.voice_wet_dry_mix) {
            return Err(EditingDnaError::invalid(
                "voiceWetDryMix",
                "must be within 0.0..=1.0",
            ));
        }
        if !self.zoom_punch_scale.is_finite() || !(1.0..=2.5).contains(&self.zoom_punch_scale) {
            return Err(EditingDnaError::invalid(
                "zoomPunchScale",
                "must be within 1.0..=2.5",
            ));
        }
        if self.j_cut_lead_in_ms > 2_000 {
            return Err(EditingDnaError::invalid(
                "jCutLeadInMs",
                "must be within 0..=2000 ms",
            ));
        }
        if self.min_pause_keep_ms > 5_000 {
            return Err(EditingDnaError::invalid(
                "minPauseKeepMs",
                "must be within 0..=5000 ms",
            ));
        }

        if let Some(ref color_id) = self.preferred_color_preset {
            let clean = color_id.trim();
            if clean.is_empty() {
                self.preferred_color_preset = None;
            } else if !builtin_filter_presets().iter().any(|p| p.id == clean) {
                return Err(EditingDnaError::invalid(
                    "preferredColorPreset",
                    format!("unknown built-in color filter preset `{clean}`"),
                ));
            } else {
                self.preferred_color_preset = Some(clean.to_string());
            }
        }

        if self.custom_font_files.len() > 16 {
            return Err(EditingDnaError::invalid(
                "customFontFiles",
                "at most 16 custom font files allowed per style pack",
            ));
        }
        let mut clean_fonts = Vec::with_capacity(self.custom_font_files.len());
        for raw_file in &self.custom_font_files {
            // Strip any directory components if extracted from a local path, then validate strictly.
            let file_only = Path::new(raw_file.trim())
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if !is_safe_font_filename(file_only) {
                return Err(EditingDnaError::invalid(
                    "customFontFiles",
                    format!(
                        "invalid custom font filename `{raw_file}` (must be a single .ttf/.otf/.woff2 filename)"
                    ),
                ));
            }
            clean_fonts.push(file_only.to_string());
        }
        self.custom_font_files = clean_fonts;

        Ok(())
    }

    /// Compiles this `CreativeStylePack` into a valid `EditingDna` v2 `StructuredPreferences`.
    pub fn to_structured_preferences(&self) -> StructuredPreferences {
        let preset_spec = find_viral_caption_preset(&self.caption_preset_id);
        let (base_preset, highlight_style, active_hl) = match self.caption_preset_id.as_str() {
            "cap.active_word_pill" => ("boxed", "pill", true),
            "cap.pop_bounce" | "cap.single_word_punch" | "cap.depth_hero" => {
                ("bold", "scale_pop", true)
            }
            "cap.bold_creator" | "cap.karaoke_fill" => ("bold", "color", true),
            "cap.keyword_emphasis" | "cap.word_reveal" => ("clean", "color", true),
            _ => (
                "clean",
                "color",
                preset_spec.as_ref().is_some_and(|p| p.active_highlight),
            ),
        };
        let sfx_intensity = if self.max_sfx_interval_sec <= 2.3 {
            SfxIntensity::Punchy
        } else if self.max_sfx_interval_sec <= 12.0 {
            SfxIntensity::Subtle
        } else {
            SfxIntensity::None
        };
        let silence_mode = if self.min_pause_keep_ms <= 80 {
            SilenceMode::Faster
        } else if self.min_pause_keep_ms <= 180 {
            SilenceMode::Fast
        } else {
            SilenceMode::Natural
        };
        let clamped_pause_ms = self.min_pause_keep_ms.clamp(100, 5_000);
        let max_words = self
            .caption_max_words
            .or_else(|| preset_spec.as_ref().and_then(|p| p.max_words_per_cue));
        let structured_max_words = max_words.filter(|w| (2..=5).contains(w));

        let mut extra = BTreeMap::new();
        extra.insert("stylePackId".into(), json!(self.id));
        extra.insert("stylePackSlug".into(), json!(self.slug));
        extra.insert("stylePackName".into(), json!(self.name));
        extra.insert("primaryFontId".into(), json!(self.primary_font_id));
        extra.insert("secondaryFontId".into(), json!(self.secondary_font_id));
        extra.insert("codeFontId".into(), json!(self.code_font_id));
        extra.insert("captionFontId".into(), json!(self.caption_font_id));
        extra.insert("captionPresetId".into(), json!(self.caption_preset_id));
        if let Some(ref sec_cap) = self.secondary_caption_preset_id {
            extra.insert("secondaryCaptionPresetId".into(), json!(sec_cap));
        }
        extra.insert("captionYNorm".into(), json!(self.caption_y_norm));
        if let Some(mw) = max_words {
            extra.insert("captionMaxWordsRaw".into(), json!(mw));
        }
        extra.insert("surfaceHex".into(), json!(self.surface_hex));
        extra.insert("primaryAccentHex".into(), json!(self.primary_accent_hex));
        extra.insert("secondaryTextHex".into(), json!(self.secondary_text_hex));
        extra.insert("dotHex".into(), json!(self.dot_hex));
        extra.insert(
            "preferredTextAnimations".into(),
            json!(self.preferred_text_animations),
        );
        extra.insert(
            "preferredSfxCategories".into(),
            json!(self.preferred_sfx_categories),
        );
        extra.insert("maxSfxIntervalSec".into(), json!(self.max_sfx_interval_sec));
        extra.insert("preferredBpmRange".into(), json!(self.preferred_bpm_range));
        extra.insert("musicCrossfadeMs".into(), json!(self.music_crossfade_ms));
        extra.insert("voiceEnhanceMode".into(), json!(self.voice_enhance_mode));
        extra.insert("voiceWetDryMix".into(), json!(self.voice_wet_dry_mix));
        extra.insert("minPauseKeepMsRaw".into(), json!(self.min_pause_keep_ms));
        if !self.custom_font_files.is_empty() {
            extra.insert("customFontFiles".into(), json!(self.custom_font_files));
        }

        let preferred_transitions = if self.j_cut_lead_in_ms >= 150 {
            Some(vec![TransitionKind::CrossDissolve])
        } else {
            None
        };

        StructuredPreferences {
            silence_mode: Some(silence_mode),
            min_pause_keep_ms: Some(clamped_pause_ms),
            auto_cut_fillers: Some(true),
            target_cut_cadence_sec: Some(if self.max_sfx_interval_sec <= 1.8 {
                2.2
            } else if self.j_cut_lead_in_ms >= 200 {
                4.0
            } else {
                3.0
            }),
            preferred_transitions,
            default_transition_ms: (self.j_cut_lead_in_ms > 0).then_some(250),
            j_cut_lead_in_ms: Some(self.j_cut_lead_in_ms),
            enable_auto_zooms: Some(self.zoom_punch_scale > 1.01),
            zoom_scale_range: Some([1.0, self.zoom_punch_scale as f32]),
            prefer_continuous_drift: Some(self.slug == "cinematic_story"),
            avoid_face_zone: Some(true),
            captions_enabled: Some(true),
            caption_preset: Some(base_preset.into()),
            preferred_caption_position: Some(if self.caption_y_norm < 0.35 {
                "top".into()
            } else {
                "bottom".into()
            }),
            caption_max_words: structured_max_words,
            active_word_highlight: Some(active_hl),
            highlight_color_hex: Some(self.primary_accent_hex.clone()),
            highlight_style: Some(highlight_style.into()),
            default_placement: Some(MotionPlacement::Auto),
            prefer_behind_subject: Some(self.caption_preset_id == "cap.depth_hero"),
            default_outro_hold_ms: None,
            preferred_color_preset: self.preferred_color_preset.clone(),
            filter_intensity: self.preferred_color_preset.as_ref().map(|_| 0.85),
            voice_polish_enabled: Some(true),
            voice_target_lufs: Some(self.voice_target_lufs),
            music_enabled: Some(true),
            preferred_music_moods: Some(vec![self.category.clone()]),
            default_music_gain_db: Some(-14.0),
            default_music_ducking_db: Some(self.music_ducking_db),
            music_end_mode: None,
            sfx_intensity: Some(sfx_intensity),
            extra,
        }
    }

    /// Synthesizes an `EditingDna` v2 `StylePlaybook` parented to `reels_9x16`.
    pub fn to_style_playbook(&self) -> StylePlaybook {
        let now = Utc::now();
        StylePlaybook {
            id: self.playbook_slug(),
            name: self.name.clone(),
            description: self.description.clone(),
            is_builtin: self.is_builtin,
            parent_playbook_id: Some(PLAYBOOK_REELS_9X16_ID.into()),
            preferences: self.to_structured_preferences(),
            pinned_notes: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Produces a `BrandKitPatch` reflecting this pack's palette and primary font classification.
    pub fn to_brand_kit_patch(&self) -> BrandKitPatch {
        let font_family = if matches!(
            self.primary_font_id.as_str(),
            "font.playfair_display" | "font.fraunces" | "font.merriweather"
        ) {
            FontFamily::Serif
        } else if self.primary_font_id == "font.jetbrains_mono" {
            FontFamily::Mono
        } else {
            FontFamily::Sans
        };
        BrandKitPatch {
            primary_accent_hex: Some(self.primary_accent_hex.clone()),
            secondary_text_hex: Some(self.secondary_text_hex.clone()),
            surface_hex: Some(self.surface_hex.clone()),
            preferred_font_family: Some(font_family),
            ..BrandKitPatch::default()
        }
    }

    /// Projects this `CreativeStylePack` into a SQLite `FTS5` `CreativeAssetRecord`.
    pub fn to_catalog_record(&self) -> CreativeAssetRecord {
        CreativeAssetRecord {
            id: self.id.clone(),
            asset_type: CreativeAssetType::StylePack,
            name: self.name.clone(),
            description: self.description.clone(),
            category: self.category.clone(),
            tags_csv: self.tags_csv.clone(),
            use_cases_csv: "full_reel_look,brand_kit,one_click_polish".into(),
            renderer_tier: RendererTier::NativeRust,
            duration_ms: None,
            license: if self.is_builtin {
                "Ugli-Owned".into()
            } else {
                "User-Custom".into()
            },
            source_origin: if self.is_builtin {
                "ugli-core/style_packs".into()
            } else {
                "user/.ugli-style.json".into()
            },
            version: "1.0.0".into(),
            install_status: if self.is_builtin {
                InstallStatus::Bundled
            } else {
                InstallStatus::UserCustom
            },
            commercial_ok: true,
            preview_ref: None,
            params_schema: None,
            type_meta: CreativeTypeMeta::StylePack {
                pack_id: self.slug.clone(),
                primary_font: self.primary_font_id.clone(),
                secondary_font: self.secondary_font_id.clone(),
                caption_style: self.caption_preset_id.clone(),
                accent_hex: self.primary_accent_hex.clone(),
                ducking_db: self.music_ducking_db,
                target_lufs: self.voice_target_lufs,
            },
        }
    }
}

/// Returns all 8 authoritative built-in short-form `CreativeStylePack` manifests
/// (`docs/ugli-lite/23-typography-captions-and-creative-catalog.md` §5.1).
pub fn builtin_style_packs() -> Vec<CreativeStylePack> {
    vec![
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.tech_creator".into(),
            slug: "tech_creator".into(),
            name: "Tech Creator".into(),
            description: "Space Grotesk + Inter (JetBrains Mono code), Active Word Pill captions, Obsidian + Pulp #FF5500 & Pith #FBE8C2, crisp 0 ms jump cuts, 1.08x punch zooms, -16 dB music ducking, and -14 LUFS voice.".into(),
            category: "tech".into(),
            is_builtin: true,
            tags_csv: "tech,saas,ai,founder,startup,code,obsidian,pulp,developer".into(),
            primary_font_id: "font.space_grotesk".into(),
            secondary_font_id: "font.inter".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.montserrat".into(),
            caption_preset_id: "cap.active_word_pill".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.71,
            caption_max_words: Some(3),
            text_template_id: Some("pulp_highlight_pill".into()),
            surface_hex: "#0E1012".into(),
            primary_accent_hex: "#FF5500".into(),
            secondary_text_hex: "#FBE8C2".into(),
            dot_hex: "#FF5500".into(),
            preferred_text_animations: vec![
                "anim.pop".into(),
                "anim.number_counter".into(),
                "anim.mask_reveal".into(),
            ],
            preferred_sfx_categories: vec![
                "interface".into(),
                "swishes".into(),
                "data".into(),
            ],
            max_sfx_interval_sec: 2.2,
            preferred_bpm_range: [108, 124],
            music_ducking_db: -16.0,
            music_crossfade_ms: 200,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.75,
            zoom_punch_scale: 1.08,
            j_cut_lead_in_ms: 0,
            min_pause_keep_ms: 0,
            preferred_color_preset: Some("crisp_daylight".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.minimal_pro".into(),
            slug: "minimal_pro".into(),
            name: "Minimal Pro".into(),
            description: "DM Sans + Fraunces, Minimal Creator captions, #111315 + #F5F5F0 + #3B82F6 slate accent, measured 150 ms breath pauses, subtle foley, and -18 dB warm ambient ducking.".into(),
            category: "minimal".into(),
            is_builtin: true,
            tags_csv: "minimal,clean,executive,calm,professional,b2b,studio".into(),
            primary_font_id: "font.dm_sans".into(),
            secondary_font_id: "font.fraunces".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.inter".into(),
            caption_preset_id: "cap.minimal_creator".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.75,
            caption_max_words: Some(4),
            text_template_id: None,
            surface_hex: "#111315".into(),
            primary_accent_hex: "#3B82F6".into(),
            secondary_text_hex: "#F5F5F0".into(),
            dot_hex: "#38BDF8".into(),
            preferred_text_animations: vec!["anim.fade_in".into(), "anim.mask_reveal".into()],
            preferred_sfx_categories: vec!["foley".into(), "swipes".into()],
            max_sfx_interval_sec: 4.0,
            preferred_bpm_range: [84, 100],
            music_ducking_db: -18.0,
            music_crossfade_ms: 300,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.70,
            zoom_punch_scale: 1.04,
            j_cut_lead_in_ms: 80,
            min_pause_keep_ms: 150,
            preferred_color_preset: Some("clean_studio".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.high_energy_viral".into(),
            slug: "high_energy_viral".into(),
            name: "High-Energy Viral".into(),
            description: "Anton + Montserrat 900, Depth Hero behind-subject + Pop Bounce captions, #0A0A0A + #FFE600 electric yellow & #FF2E54, 1.14x whip zooms on downbeats, StudioIsolation 0.80, and -13 dB drop-driven music.".into(),
            category: "viral".into(),
            is_builtin: true,
            tags_csv: "viral,energetic,fast,hook,youtube,tiktok,punch,depth_hero".into(),
            primary_font_id: "font.anton".into(),
            secondary_font_id: "font.montserrat".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.anton".into(),
            caption_preset_id: "cap.depth_hero".into(),
            secondary_caption_preset_id: Some("cap.pop_bounce".into()),
            caption_y_norm: 0.70,
            caption_max_words: Some(2),
            text_template_id: None,
            surface_hex: "#0A0A0A".into(),
            primary_accent_hex: "#FFE600".into(),
            secondary_text_hex: "#FF2E54".into(),
            dot_hex: "#FACC15".into(),
            preferred_text_animations: vec![
                "anim.pop".into(),
                "anim.kinetic_typography".into(),
                "anim.shake".into(),
            ],
            preferred_sfx_categories: vec![
                "whooshes".into(),
                "impacts".into(),
                "risers".into(),
                "pops".into(),
            ],
            max_sfx_interval_sec: 1.5,
            preferred_bpm_range: [120, 140],
            music_ducking_db: -13.0,
            music_crossfade_ms: 150,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::StudioIsolation,
            voice_wet_dry_mix: 0.80,
            zoom_punch_scale: 1.14,
            j_cut_lead_in_ms: 0,
            min_pause_keep_ms: 0,
            preferred_color_preset: Some("vibrant_pop".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.cinematic_story".into(),
            slug: "cinematic_story".into(),
            name: "Cinematic Story".into(),
            description: "Playfair Display + Inter, Cinematic Sub captions, #0B0C0E + #E8DCC4 warm cream, warm film grade, 400 ms acrossfade strings/piano swell, 250 ms J/L-cuts, and 1.03x slow push.".into(),
            category: "cinematic".into(),
            is_builtin: true,
            tags_csv: "cinematic,film,narrative,documentary,warm,storytelling".into(),
            primary_font_id: "font.playfair_display".into(),
            secondary_font_id: "font.inter".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.inter".into(),
            caption_preset_id: "cap.cinematic_sub".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.76,
            caption_max_words: Some(5),
            text_template_id: None,
            surface_hex: "#0B0C0E".into(),
            primary_accent_hex: "#E8DCC4".into(),
            secondary_text_hex: "#F5F5F0".into(),
            dot_hex: "#E8DCC4".into(),
            preferred_text_animations: vec!["anim.blur_reveal".into(), "anim.fade_in".into()],
            preferred_sfx_categories: vec![
                "cinematic-hits".into(),
                "shimmers".into(),
                "reverse-whooshes".into(),
            ],
            max_sfx_interval_sec: 5.0,
            preferred_bpm_range: [68, 88],
            music_ducking_db: -17.0,
            music_crossfade_ms: 400,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.70,
            zoom_punch_scale: 1.03,
            j_cut_lead_in_ms: 250,
            min_pause_keep_ms: 260,
            preferred_color_preset: Some("warm_film".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.educational_explainer".into(),
            slug: "educational_explainer".into(),
            name: "Educational Explainer".into(),
            description: "Poppins + Inter, Keyword Emphasis captions, #10141C + #22C55E emerald & #FACC15, marker highlight reveals & animated underlines, writing/data SFX, and -17 dB lo-fi groove.".into(),
            category: "educational".into(),
            is_builtin: true,
            tags_csv: "educational,explainer,tutorial,course,teaching,chart,howto".into(),
            primary_font_id: "font.poppins".into(),
            secondary_font_id: "font.inter".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.poppins".into(),
            caption_preset_id: "cap.keyword_emphasis".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.74,
            caption_max_words: Some(4),
            text_template_id: None,
            surface_hex: "#10141C".into(),
            primary_accent_hex: "#22C55E".into(),
            secondary_text_hex: "#FACC15".into(),
            dot_hex: "#22C55E".into(),
            preferred_text_animations: vec![
                "anim.highlight_reveal".into(),
                "anim.animated_underline".into(),
                "anim.word_stagger".into(),
            ],
            preferred_sfx_categories: vec![
                "writing-and-drawing".into(),
                "tones".into(),
                "pops".into(),
                "data".into(),
            ],
            max_sfx_interval_sec: 2.8,
            preferred_bpm_range: [96, 112],
            music_ducking_db: -17.0,
            music_crossfade_ms: 250,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.75,
            zoom_punch_scale: 1.07,
            j_cut_lead_in_ms: 60,
            min_pause_keep_ms: 140,
            preferred_color_preset: Some("clean_studio".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.podcast_clip".into(),
            slug: "podcast_clip".into(),
            name: "Podcast Clip".into(),
            description: "Manrope + Anton, Active Word Pill captions, #121016 + #F97316 warm amber, 48 kHz StudioIsolation 0.75, YuNet speaker-turn auto-framing, minimal hook hits, and -21 dB subtle bed.".into(),
            category: "podcast".into(),
            is_builtin: true,
            tags_csv: "podcast,interview,conversation,voice,clip,talking_head".into(),
            primary_font_id: "font.manrope".into(),
            secondary_font_id: "font.anton".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.montserrat".into(),
            caption_preset_id: "cap.active_word_pill".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.73,
            caption_max_words: Some(3),
            text_template_id: None,
            surface_hex: "#121016".into(),
            primary_accent_hex: "#F97316".into(),
            secondary_text_hex: "#FFFFFF".into(),
            dot_hex: "#F97316".into(),
            preferred_text_animations: vec!["anim.slide_in".into(), "anim.pop".into()],
            preferred_sfx_categories: vec!["cinematic-hits".into()],
            max_sfx_interval_sec: 12.0,
            preferred_bpm_range: [76, 98],
            music_ducking_db: -21.0,
            music_crossfade_ms: 350,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::StudioIsolation,
            voice_wet_dry_mix: 0.75,
            zoom_punch_scale: 1.06,
            j_cut_lead_in_ms: 120,
            min_pause_keep_ms: 160,
            preferred_color_preset: Some("warm_film".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.editorial_lifestyle".into(),
            slug: "editorial_lifestyle".into(),
            name: "Editorial Lifestyle".into(),
            description: "Fraunces + DM Sans, Standard Multiline captions, #181512 + #FAF3E8 paper cream & #D97706 amber, card/camera foley, beat-aligned downbeat montage cuts, and -15 dB indie groove.".into(),
            category: "editorial".into(),
            is_builtin: true,
            tags_csv: "editorial,lifestyle,design,fashion,aesthetic,vlog,collage".into(),
            primary_font_id: "font.fraunces".into(),
            secondary_font_id: "font.dm_sans".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.dm_sans".into(),
            caption_preset_id: "cap.standard_multiline".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.75,
            caption_max_words: Some(4),
            text_template_id: None,
            surface_hex: "#181512".into(),
            primary_accent_hex: "#D97706".into(),
            secondary_text_hex: "#FAF3E8".into(),
            dot_hex: "#D97706".into(),
            preferred_text_animations: vec!["anim.mask_reveal".into(), "anim.typewriter".into()],
            preferred_sfx_categories: vec!["foley".into(), "camera".into()],
            max_sfx_interval_sec: 3.2,
            preferred_bpm_range: [90, 108],
            music_ducking_db: -15.0,
            music_crossfade_ms: 300,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.70,
            zoom_punch_scale: 1.05,
            j_cut_lead_in_ms: 100,
            min_pause_keep_ms: 150,
            preferred_color_preset: Some("soft_matte".into()),
            custom_font_files: Vec::new(),
        },
        CreativeStylePack {
            schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
            id: "style.product_demo".into(),
            slug: "product_demo".into(),
            name: "Product Demo".into(),
            description: "Sora + Inter, Keyword Emphasis captions, #0D1117 + #38BDF8 cyan & #FFFFFF, spring/number_counter/scale_reveal animations, crisp UI click/swipe/logo-sting SFX, and -16 dB studio groove.".into(),
            category: "product".into(),
            is_builtin: true,
            tags_csv: "product,demo,launch,ui,walkthrough,app,software".into(),
            primary_font_id: "font.sora".into(),
            secondary_font_id: "font.inter".into(),
            code_font_id: "font.jetbrains_mono".into(),
            caption_font_id: "font.inter".into(),
            caption_preset_id: "cap.keyword_emphasis".into(),
            secondary_caption_preset_id: None,
            caption_y_norm: 0.74,
            caption_max_words: Some(4),
            text_template_id: None,
            surface_hex: "#0D1117".into(),
            primary_accent_hex: "#38BDF8".into(),
            secondary_text_hex: "#FFFFFF".into(),
            dot_hex: "#06B6D4".into(),
            preferred_text_animations: vec![
                "anim.spring".into(),
                "anim.number_counter".into(),
                "anim.scale_reveal".into(),
            ],
            preferred_sfx_categories: vec![
                "interface".into(),
                "swipes".into(),
                "logo-stings".into(),
            ],
            max_sfx_interval_sec: 2.4,
            preferred_bpm_range: [108, 120],
            music_ducking_db: -16.0,
            music_crossfade_ms: 200,
            voice_target_lufs: -14.0,
            voice_enhance_mode: VoiceEnhanceMode::CleanFast,
            voice_wet_dry_mix: 0.75,
            zoom_punch_scale: 1.10,
            j_cut_lead_in_ms: 0,
            min_pause_keep_ms: 100,
            preferred_color_preset: Some("crisp_daylight".into()),
            custom_font_files: Vec::new(),
        },
    ]
}

/// Resolves `<app_data_dir>/styles` (honoring `UGLI_APP_DATA_DIR`).
pub fn default_user_styles_dir() -> Option<PathBuf> {
    Some(OsPaths::resolve()?.app_data_dir.join("styles"))
}

fn effective_styles_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(default_user_styles_dir)
}

/// Loads all valid user `.ugli-style.json` packs from `<app_data_dir>/styles/` sorted by slug.
pub fn load_user_style_packs(
    styles_dir: Option<&Path>,
) -> Result<Vec<CreativeStylePack>, EditingDnaError> {
    let Some(dir) = effective_styles_dir(styles_dir) else {
        return Ok(Vec::new());
    };
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(&dir)
        .map_err(|e| EditingDnaError::storage(format!("failed reading styles directory: {e}")))?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|e| EditingDnaError::storage(format!("failed reading styles entry: {e}")))?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.ends_with(".ugli-style.json") {
            continue;
        }
        if meta.len() > MAX_STYLE_PACK_JSON_BYTES as u64 {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut pack) = serde_json::from_str::<CreativeStylePack>(&raw) else {
            continue;
        };
        pack.is_builtin = false;
        if pack.validate_and_normalize().is_ok() {
            out.push(pack);
        }
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(out)
}

/// Lists all 8 built-in `CreativeStylePack` manifests followed by saved user `.ugli-style.json` packs.
pub fn list_all_style_packs(
    styles_dir: Option<&Path>,
) -> Result<Vec<CreativeStylePack>, EditingDnaError> {
    let mut packs = builtin_style_packs();
    packs.extend(load_user_style_packs(styles_dir)?);
    Ok(packs)
}

/// Resolves a built-in or user `CreativeStylePack` by canonical ID (`"style.tech_creator"`,
/// `"style.custom.founder"`), slug (`"tech_creator"`), playbook slug (`"style_tech_creator"`),
/// or human-readable UI name (`"Tech Creator"`, `"Product Launch"`).
pub fn resolve_style_pack(
    raw_id_or_slug: &str,
    styles_dir: Option<&Path>,
) -> Option<CreativeStylePack> {
    let trimmed = raw_id_or_slug.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm_slug = normalize_pack_lookup_slug(trimmed);
    let alias_slug = match norm_slug.as_str() {
        "product_launch" | "crisp_product_demo" => "product_demo",
        "tech_&_saas_creator" => "tech_creator",
        "minimal_pro_studio" => "minimal_pro",
        "podcast_highlight_clip" => "podcast_clip",
        other => other,
    };

    for builtin in builtin_style_packs() {
        if builtin.slug == alias_slug
            || builtin.id.eq_ignore_ascii_case(trimmed)
            || builtin.name.eq_ignore_ascii_case(trimmed)
        {
            return Some(builtin);
        }
    }

    let user_packs = load_user_style_packs(styles_dir).ok()?;
    user_packs.into_iter().find(|p| {
        p.slug == alias_slug
            || p.id.eq_ignore_ascii_case(trimmed)
            || p.playbook_slug().eq_ignore_ascii_case(trimmed)
            || p.name.eq_ignore_ascii_case(trimmed)
    })
}

/// Atomically writes a validated user `CreativeStylePack` to `<styles_dir>/<slug>.ugli-style.json`.
pub fn save_user_style_pack(
    pack: &CreativeStylePack,
    styles_dir: Option<&Path>,
) -> Result<(CreativeStylePack, PathBuf), EditingDnaError> {
    let dir = effective_styles_dir(styles_dir).ok_or_else(|| {
        EditingDnaError::storage("could not resolve Ugli app data styles directory")
    })?;
    let mut clean = pack.clone();
    clean.is_builtin = false;
    clean.schema_version = UGLI_STYLE_PACK_SCHEMA_VERSION;
    clean.validate_and_normalize()?;

    fs::create_dir_all(&dir)
        .map_err(|e| EditingDnaError::storage(format!("failed creating styles dir: {e}")))?;

    let json_bytes = serde_json::to_vec_pretty(&clean)
        .map_err(|e| EditingDnaError::storage(format!("failed serializing style pack: {e}")))?;
    if json_bytes.len() > MAX_STYLE_PACK_JSON_BYTES {
        return Err(EditingDnaError::invalid(
            "stylePack",
            "serialized .ugli-style.json exceeds 256 KB maximum size",
        ));
    }

    let filename = format!("{}.ugli-style.json", clean.slug);
    let final_path = dir.join(&filename);
    let tmp_path = dir.join(format!(".{filename}.{}.tmp", Uuid::now_v7()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp_path)
        .map_err(|e| EditingDnaError::storage(format!("failed creating temp style file: {e}")))?;
    let write_res = (|| -> std::io::Result<()> {
        f.write_all(&json_bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &final_path)?;
        #[cfg(unix)]
        if let Ok(df) = fs::File::open(&dir) {
            let _ = df.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(EditingDnaError::storage(format!(
            "failed writing `{}`: {e}",
            final_path.display()
        )));
    }

    Ok((clean, final_path))
}

/// Deletes a user `.ugli-style.json` pack by ID or slug (built-in packs are protected).
pub fn delete_user_style_pack(
    raw_id_or_slug: &str,
    styles_dir: Option<&Path>,
) -> Result<bool, EditingDnaError> {
    let slug = normalize_pack_lookup_slug(raw_id_or_slug);
    if !is_valid_slug(&slug) {
        return Err(EditingDnaError::invalid("slug", "invalid style pack slug"));
    }
    if is_builtin_style_pack_slug(&slug) {
        return Err(EditingDnaError::invalid(
            "stylePackId",
            format!("built-in Style Pack `style.{slug}` cannot be deleted"),
        ));
    }
    let dir = effective_styles_dir(styles_dir).ok_or_else(|| {
        EditingDnaError::storage("could not resolve Ugli app data styles directory")
    })?;
    let path = dir.join(format!("{slug}.ugli-style.json"));
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(EditingDnaError::storage(format!(
            "failed deleting `{}`: {e}",
            path.display()
        ))),
    }
}

/// Exports a validated, privacy-sanitized `.ugli-style.json` payload (`schemaVersion: 1`).
pub fn export_style_pack_json(pack: &CreativeStylePack) -> Result<String, EditingDnaError> {
    let mut clean = pack.clone();
    clean.validate_and_normalize()?;
    serde_json::to_string_pretty(&clean)
        .map_err(|e| EditingDnaError::storage(format!("failed serializing style pack: {e}")))
}

/// Parses, strictly validates, and saves an imported `.ugli-style.json` payload.
pub fn import_user_style_pack_json(
    raw_json: &str,
    slug_override: Option<&str>,
    name_override: Option<&str>,
    styles_dir: Option<&Path>,
) -> Result<(CreativeStylePack, PathBuf), EditingDnaError> {
    if raw_json.len() > MAX_STYLE_PACK_JSON_BYTES {
        return Err(EditingDnaError::invalid(
            "rawJson",
            "style pack JSON exceeds 256 KB maximum size",
        ));
    }
    let mut pack: CreativeStylePack = serde_json::from_str(raw_json)
        .map_err(|e| EditingDnaError::invalid("rawJson", format!("malformed JSON: {e}")))?;
    pack.is_builtin = false;
    if let Some(name) = name_override.map(str::trim).filter(|s| !s.is_empty()) {
        pack.name = name.to_string();
    }
    if let Some(slug) = slug_override.map(str::trim).filter(|s| !s.is_empty()) {
        pack.slug = slug.to_ascii_lowercase();
    } else if is_builtin_style_pack_slug(&pack.slug) {
        pack.slug = format!("{}_custom", pack.slug);
    }
    save_user_style_pack(&pack, styles_dir)
}

/// Extracts the current project's fonts, brand hex colors, caption preset, mixing, and color look
/// into a validated user `CreativeStylePack` ready to save as `<slug>.ugli-style.json`.
pub fn extract_style_pack_from_document(
    doc: &Document,
    name: &str,
    slug: Option<&str>,
    description: Option<&str>,
) -> Result<CreativeStylePack, EditingDnaError> {
    let clean_name = sanitize_text("name", name, 80)?;
    if clean_name.is_empty() {
        return Err(EditingDnaError::invalid("name", "must be non-empty"));
    }
    let mut derived_slug = match slug.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_ascii_lowercase(),
        None => slugify_name(&clean_name),
    };
    if is_builtin_style_pack_slug(&derived_slug) {
        derived_slug = format!("{derived_slug}_brand");
    }

    let base = doc
        .project
        .project_style_override
        .as_ref()
        .and_then(|ov| {
            ov.preferences
                .extra
                .get("stylePackId")
                .and_then(Value::as_str)
                .or(ov.playbook_id.as_deref())
        })
        .and_then(|id| resolve_style_pack(id, None))
        .unwrap_or_else(|| builtin_style_packs().remove(0));

    let primary_font_id = doc
        .project
        .timed_texts
        .first()
        .map(|t| t.style.resolved_font_id())
        .and_then(|f| is_valid_font_reference(&f))
        .unwrap_or_else(|| base.primary_font_id.clone());

    let caption_font_id = doc
        .captions
        .style
        .font_id
        .as_deref()
        .and_then(is_valid_font_reference)
        .unwrap_or_else(|| base.caption_font_id.clone());

    let caption_preset_id = doc
        .captions
        .style
        .viral_preset
        .as_deref()
        .and_then(canonical_viral_caption_preset)
        .map(str::to_string)
        .unwrap_or_else(|| base.caption_preset_id.clone());

    let primary_accent_hex = normalize_hex_color(&doc.captions.style.highlight_color)
        .unwrap_or_else(|| base.primary_accent_hex.clone());

    let music_ducking_db = doc
        .project
        .music_track
        .as_ref()
        .map(|m| m.ducking_db)
        .or_else(|| {
            doc.project
                .audio_clips
                .iter()
                .find(|c| c.kind == AudioClipKind::Music)
                .map(|c| c.ducking_db)
        })
        .unwrap_or(base.music_ducking_db)
        .clamp(MIN_DUCKING_DB, MAX_DUCKING_DB);

    let preferred_color_preset = doc
        .project
        .color_grades
        .iter()
        .find_map(|g| g.preset_id.clone())
        .filter(|pid| builtin_filter_presets().iter().any(|p| &p.id == pid))
        .or_else(|| base.preferred_color_preset.clone());

    let mut custom_font_files = Vec::new();
    for src in doc.project.sources() {
        if let Some(fname) = src.path.file_name().and_then(|n| n.to_str())
            && is_safe_font_filename(fname)
            && !custom_font_files.iter().any(|f| f == fname)
        {
            custom_font_files.push(fname.to_string());
        }
    }

    let mut pack = CreativeStylePack {
        schema_version: UGLI_STYLE_PACK_SCHEMA_VERSION,
        id: format!("style.custom.{derived_slug}"),
        slug: derived_slug,
        name: clean_name.clone(),
        description: description
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "Custom brand style pack extracted from `{}`.",
                    doc.project.name
                )
            }),
        category: "brand".into(),
        is_builtin: false,
        tags_csv: "custom,brand,user_style".into(),
        primary_font_id,
        secondary_font_id: base.secondary_font_id,
        code_font_id: base.code_font_id,
        caption_font_id,
        caption_preset_id,
        secondary_caption_preset_id: None,
        caption_y_norm: doc
            .captions
            .style
            .y_norm
            .unwrap_or(base.caption_y_norm)
            .clamp(0.05, 0.95),
        caption_max_words: doc
            .captions
            .style
            .max_words_per_cue
            .or(base.caption_max_words),
        text_template_id: base.text_template_id,
        surface_hex: base.surface_hex,
        primary_accent_hex: primary_accent_hex.clone(),
        secondary_text_hex: base.secondary_text_hex,
        dot_hex: primary_accent_hex,
        preferred_text_animations: base.preferred_text_animations,
        preferred_sfx_categories: base.preferred_sfx_categories,
        max_sfx_interval_sec: base.max_sfx_interval_sec,
        preferred_bpm_range: base.preferred_bpm_range,
        music_ducking_db,
        music_crossfade_ms: base.music_crossfade_ms,
        voice_target_lufs: doc.project.voice_polish.target_lufs.clamp(-24.0, -10.0),
        voice_enhance_mode: doc.project.voice_polish.enhance_mode,
        voice_wet_dry_mix: doc.project.voice_polish.wet_dry_mix.clamp(0.0, 1.0),
        zoom_punch_scale: base.zoom_punch_scale,
        j_cut_lead_in_ms: base.j_cut_lead_in_ms,
        min_pause_keep_ms: base.min_pause_keep_ms,
        preferred_color_preset,
        custom_font_files,
    };
    pack.validate_and_normalize()?;
    Ok(pack)
}

fn map_font_id_to_legacy_text_family(font_id: &str) -> TextFamily {
    match font_id {
        "font.jetbrains_mono" => TextFamily::Mono,
        "font.playfair_display" | "font.fraunces" | "font.merriweather" => TextFamily::Serif,
        _ => TextFamily::Sans,
    }
}

/// Atomically applies `pack` to a cloned working `Document` (zero retranscription, full
/// `working.validate()` rollback on any error).
pub fn apply_style_pack_to_document(
    doc: &mut Document,
    pack: &CreativeStylePack,
    apply_to_existing_layers: bool,
) -> Result<AppliedStylePackSummary, EditingDnaError> {
    let mut validated = pack.clone();
    validated.validate_and_normalize()?;

    let preset_spec = find_viral_caption_preset(&validated.caption_preset_id).ok_or_else(|| {
        EditingDnaError::invalid(
            "captionPresetId",
            format!(
                "unknown viral caption preset `{}`",
                validated.caption_preset_id
            ),
        )
    })?;

    let mut working = doc.clone();

    // 1. Per-project EditingDna v2 override (`project_style_override`)
    let mut ov: ProjectStyleOverride = working
        .project
        .project_style_override
        .clone()
        .unwrap_or_default();
    ov.playbook_id = Some(validated.playbook_slug());
    ov.preferences = validated.to_structured_preferences();
    ov.validate()?;
    working.project.project_style_override = Some(ov);

    // 2. Zero-retranscribe viral caption restyle (`working.words` and `working.sentences` untouched,
    //    while synchronizing both `working.captions.style` AND `working.captions.visuals.style` Appearance!)
    let mut next_caption_style = working.captions.style.clone();
    apply_viral_preset_defaults(&mut next_caption_style, &preset_spec);
    next_caption_style.font_id = Some(validated.caption_font_id.clone());
    if is_valid_hex_color(&validated.primary_accent_hex) {
        next_caption_style.highlight_color = validated.primary_accent_hex.clone();
    }
    next_caption_style.y_norm = Some(validated.caption_y_norm);
    if let Some(mw) = validated.caption_max_words {
        next_caption_style.max_words_per_cue = Some(mw);
    }
    let (mut next_captions, _) = crate::captions::edit::apply(
        &working,
        crate::captions::edit::Operation::Style {
            value: next_caption_style,
        },
    )
    .map_err(|e| EditingDnaError::invalid("captions.style", e))?;
    if validated.caption_font_id.starts_with("font.custom.") {
        next_captions.style.font_id = Some(validated.caption_font_id.clone());
    }
    working.captions = next_captions;

    // 3. Studio Voice Polish & -14 LUFS mastering target
    working.project.voice_polish.enabled = true;
    working.project.voice_polish.target_lufs = validated.voice_target_lufs;
    working.project.voice_polish.true_peak_dbtp = -1.0;
    working.project.voice_polish.enhance_mode = validated.voice_enhance_mode;
    working.project.voice_polish.wet_dry_mix = validated.voice_wet_dry_mix;

    let mut updated_timed_texts = 0usize;
    let mut updated_graphic_assets = 0usize;
    let mut updated_graphic_ids = Vec::new();
    let mut updated_music_items = 0usize;
    let mut updated_color_grades = 0usize;

    if apply_to_existing_layers {
        // 4. Existing music bed & music audio clips ducking dB
        if let Some(ref mut mt) = working.project.music_track
            && (mt.ducking_db - validated.music_ducking_db).abs() > 1e-6
        {
            mt.ducking_db = validated.music_ducking_db;
            updated_music_items += 1;
        }
        for clip in &mut working.project.audio_clips {
            if clip.kind == AudioClipKind::Music {
                let mut changed = false;
                if (clip.ducking_db - validated.music_ducking_db).abs() > 1e-6 {
                    clip.ducking_db = validated.music_ducking_db;
                    changed = true;
                }
                if validated.music_crossfade_ms > 0 && clip.crossfade_prev_ms == 0 {
                    clip.crossfade_prev_ms = validated.music_crossfade_ms;
                    changed = true;
                }
                if changed {
                    updated_music_items += 1;
                }
            }
        }

        // 5. Existing sequence-clock TimedText overlays (restyle font without flattening text/timing)
        let mapped_family = map_font_id_to_legacy_text_family(&validated.primary_font_id);
        for tt in &mut working.project.timed_texts {
            if tt.style.font_id.as_deref() != Some(validated.primary_font_id.as_str())
                || tt.style.family != mapped_family
            {
                tt.style.font_id = Some(validated.primary_font_id.clone());
                tt.style.family = mapped_family;
                updated_timed_texts += 1;
            }
        }

        // 6. Existing parameterized `GraphicAsset` definitions (accent color & allowed font params)
        let project_sources = working.project.sources().to_vec();
        let primary_font_family = find_bundled_font(&validated.primary_font_id)
            .map(|f| f.family.to_string())
            .unwrap_or_else(|| validated.primary_font_id.clone());
        for asset in &mut working.project.graphic_assets {
            let mut patch = Map::new();
            let mut font_patched = false;
            for spec in &asset.manifest.parameters {
                let lower_id = spec.id.to_ascii_lowercase();
                match spec.param_type {
                    GraphicParameterType::Color
                        if lower_id.contains("accent")
                            || lower_id.contains("highlight")
                            || lower_id == "primarycolor" =>
                    {
                        let cand = Value::String(validated.primary_accent_hex.clone());
                        if spec.validate_value(&cand, &project_sources).is_ok() {
                            patch.insert(spec.id.clone(), cand);
                        }
                    }
                    GraphicParameterType::Font => {
                        let cand = Value::String(primary_font_family.clone());
                        if spec.validate_value(&cand, &project_sources).is_ok() {
                            patch.insert(spec.id.clone(), cand);
                            font_patched = true;
                        }
                    }
                    _ => {}
                }
            }
            if !patch.is_empty()
                && asset
                    .manifest
                    .apply_parameter_patch(&patch, &project_sources)
                    .unwrap_or(false)
            {
                if font_patched
                    && find_bundled_font(&primary_font_family).is_some()
                    && !asset
                        .font_families
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(&primary_font_family))
                {
                    asset.font_families.push(primary_font_family.clone());
                }
                asset.source_revision = asset.source_revision.saturating_add(1).max(1);
                asset.render_status = GraphicRenderState::Unrendered;
                asset.draft_artifact = None;
                asset.final_artifact = None;
                updated_graphic_assets += 1;
                updated_graphic_ids.push(asset.id.clone());
            }
        }
        if !updated_graphic_ids.is_empty() {
            for ovl in &mut working.project.media_overlays {
                if ovl
                    .graphic_asset_id
                    .as_ref()
                    .is_some_and(|gid| updated_graphic_ids.contains(gid))
                {
                    ovl.asset_path.clear();
                }
            }
        }

        // 7. Apply preferred color look to kept video sources without custom LUTs
        if let Some(ref preset_id) = validated.preferred_color_preset
            && let Some(filter_preset) = builtin_filter_presets()
                .into_iter()
                .find(|p| &p.id == preset_id)
        {
            let source_ids: Vec<String> = working
                .project
                .sources()
                .iter()
                .map(|s| s.id.as_uuid().to_string())
                .collect();
            for sid in source_ids {
                if let Some(existing) = working
                    .project
                    .color_grades
                    .iter_mut()
                    .find(|g| g.source_id == sid && g.scope == ColorGradeScope::AllTracks)
                {
                    if existing.lut_path.is_none()
                        && existing.preset_id.as_deref() != Some(preset_id.as_str())
                    {
                        *existing = filter_preset.to_color_grade(sid, 0.85);
                        updated_color_grades += 1;
                    }
                } else {
                    working
                        .project
                        .color_grades
                        .push(filter_preset.to_color_grade(sid, 0.85));
                    updated_color_grades += 1;
                }
            }
        }
    }

    working.validate().map_err(|e| {
        EditingDnaError::invalid(
            "document",
            format!("style pack produced invalid project state: {e}"),
        )
    })?;

    *doc = working;

    Ok(AppliedStylePackSummary {
        style_pack_id: validated.id.clone(),
        slug: validated.slug.clone(),
        name: validated.name.clone(),
        playbook_id: validated.playbook_slug(),
        caption_preset_id: validated.caption_preset_id.clone(),
        caption_font_id: validated.caption_font_id.clone(),
        primary_font_id: validated.primary_font_id.clone(),
        primary_accent_hex: validated.primary_accent_hex.clone(),
        music_ducking_db: validated.music_ducking_db,
        voice_target_lufs: validated.voice_target_lufs,
        voice_enhance_mode: validated.voice_enhance_mode,
        updated_timed_texts,
        updated_graphic_assets,
        updated_graphic_ids,
        updated_music_items,
        updated_color_grades,
    })
}
