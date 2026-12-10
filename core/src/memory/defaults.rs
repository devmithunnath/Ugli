//! Direct Rust-enforced edit defaults: compiles resolved `EffectiveEditingStyle` into
//! Ugli's edit builders so both Studio and MCP automatically inherit the creator's Editing DNA
//! whenever an argument is omitted, while explicit arguments ALWAYS override learned defaults.
use super::model::{EffectiveEditingStyle, GlobalEditingDna, MotionPlacement, ProjectStyleContext};
use super::resolver::resolve_effective_style;
use super::store::EditingDnaStore;
use crate::captions::Style as CaptionStyle;
use crate::model::{
    animation::{AnimationPlacement, AnimationTemplateId},
    audio_mix::AudioEndMode,
    transition::{DEFAULT_TRANSITION_MS, TransitionKind},
};
use crate::project::Document;
use serde_json::{Map, Value};
use std::path::Path;

/// Resolve the active `EffectiveEditingStyle` for `doc` from global Editing DNA + per-project override.
/// Never fails on missing/uninitialized DNA store (gracefully uses `GlobalEditingDna::default()`).
pub fn resolve_document_effective_style(
    doc: &Document,
    dna_dir: Option<&Path>,
) -> EffectiveEditingStyle {
    let dna = EditingDnaStore::open(dna_dir)
        .and_then(|s| s.load())
        .unwrap_or_else(|_| GlobalEditingDna::default());
    let ctx = ProjectStyleContext::from_project(&doc.project, false);
    resolve_effective_style(&dna, &ctx, doc.project.project_style_override.as_ref())
}

/// Music bed defaults (`gain_db`, `ducking_db`, `end_mode`) for omitted arguments.
pub fn resolved_music_defaults(effective: &EffectiveEditingStyle) -> (f64, f64, AudioEndMode) {
    let gain = effective.preferences.default_music_gain_db.unwrap_or(-14.0);
    let duck = effective
        .preferences
        .default_music_ducking_db
        .unwrap_or(-12.0);
    let end_mode = effective
        .preferences
        .music_end_mode
        .unwrap_or(AudioEndMode::Fade);
    (gain, duck, end_mode)
}

/// Apply resolved caption style preferences onto `style` strictly for keys NOT present in `explicit_patch`.
pub fn apply_caption_style_defaults(
    style: &mut CaptionStyle,
    explicit_patch: Option<&Map<String, Value>>,
    effective: &EffectiveEditingStyle,
) {
    let is_explicit = |k: &str| explicit_patch.is_some_and(|m| m.contains_key(k));
    let p = &effective.preferences;

    if !is_explicit("preset")
        && let Some(ref preset) = p.caption_preset
        && ["clean", "bold", "boxed"].contains(&preset.as_str())
    {
        style.preset = preset.clone();
    }
    if !is_explicit("position")
        && let Some(ref pos) = p.preferred_caption_position
        && ["bottom", "top"].contains(&pos.as_str())
    {
        style.position = pos.clone();
    }
    if !is_explicit("maxWordsPerCue")
        && let Some(words) = p.caption_max_words
        && (2..=5).contains(&words)
    {
        style.max_words_per_cue = Some(words);
    }
    if !is_explicit("activeWordHighlight")
        && let Some(hl) = p.active_word_highlight
    {
        style.active_word_highlight = hl;
    }
    if !is_explicit("highlightColor")
        && let Some(ref hex) = p.highlight_color_hex
        && super::model::is_valid_hex_color(hex)
    {
        style.highlight_color = hex.clone();
    }
    if !is_explicit("highlightStyle")
        && let Some(ref hs) = p.highlight_style
        && ["color", "pill", "scale_pop"].contains(&hs.as_str())
    {
        style.highlight_style = hs.clone();
    }
    if !is_explicit("viralPreset")
        && !is_explicit("presetId")
        && let Some(vp) = p.extra.get("captionPresetId").and_then(Value::as_str)
        && let Some(canon) = crate::captions::viral::canonical_viral_caption_preset(vp)
    {
        style.viral_preset = Some(canon.to_string());
    }
    if !is_explicit("fontId")
        && let Some(fid) = p.extra.get("captionFontId").and_then(Value::as_str)
        && crate::typography::find_bundled_font(fid).is_some()
    {
        style.font_id = Some(fid.to_string());
    }
}

/// Map resolved `MotionPlacement` to `AnimationPlacement`.
pub fn resolved_animation_placement(effective: &EffectiveEditingStyle) -> AnimationPlacement {
    match effective.preferences.default_placement {
        Some(MotionPlacement::Top) => AnimationPlacement::Top,
        Some(MotionPlacement::Center) => AnimationPlacement::Center,
        Some(MotionPlacement::Bottom) => AnimationPlacement::Bottom,
        Some(MotionPlacement::Auto) | None => AnimationPlacement::Auto,
    }
}

/// Creator Brand Kit defaults for `apply_animation_template` when fields are omitted or `"auto"`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrandAnimationDefaults {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub handle: Option<String>,
    pub accent_hex: String,
    pub behind_subject: Option<bool>,
}

pub fn resolved_brand_animation_fields(
    template: AnimationTemplateId,
    effective: &EffectiveEditingStyle,
) -> BrandAnimationDefaults {
    let bk = &effective.brand_kit;
    let (title, subtitle, handle) = match template {
        AnimationTemplateId::LowerThird => (
            bk.display_name.clone().or_else(|| bk.brand_name.clone()),
            bk.role_or_tagline.clone(),
            None,
        ),
        AnimationTemplateId::SocialCtaEndcard => (
            bk.default_cta_text
                .clone()
                .or_else(|| bk.brand_name.clone()),
            None,
            bk.handle_or_url.clone(),
        ),
        _ => (None, None, bk.handle_or_url.clone()),
    };
    BrandAnimationDefaults {
        title,
        subtitle,
        handle,
        accent_hex: bk.primary_accent_hex.clone(),
        behind_subject: effective.preferences.prefer_behind_subject,
    }
}

/// Transition defaults: `(preferred_kind, duration_ms, j_cut_lead_in_ms)`.
pub fn resolved_transition_defaults(
    effective: &EffectiveEditingStyle,
) -> (Option<TransitionKind>, u32, u32) {
    let kind = effective
        .preferences
        .preferred_transitions
        .as_deref()
        .and_then(|v| v.first())
        .copied();
    let dur = effective
        .preferences
        .default_transition_ms
        .unwrap_or(DEFAULT_TRANSITION_MS);
    let j_cut = effective.preferences.j_cut_lead_in_ms.unwrap_or(0);
    (kind, dur, j_cut)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZoomDefaults {
    pub scale: Option<f64>,
    pub start_scale: Option<f64>,
    pub end_scale: Option<f64>,
}

/// Zoom scale / continuous-drift defaults when omitted in `add_zoom`.
pub fn resolved_zoom_defaults(effective: &EffectiveEditingStyle) -> ZoomDefaults {
    let Some([lo, hi]) = effective.preferences.zoom_scale_range else {
        return ZoomDefaults::default();
    };
    let lo_f = f64::from(lo).clamp(1.0, 3.0);
    let hi_f = f64::from(hi).clamp(lo_f, 3.0);
    let scale = ((lo_f + hi_f) * 0.5).clamp(1.0, 3.0);
    if effective.preferences.prefer_continuous_drift == Some(true) && (hi_f - lo_f) >= 0.02 {
        ZoomDefaults {
            scale: Some(scale),
            start_scale: Some(lo_f),
            end_scale: Some(hi_f),
        }
    } else {
        ZoomDefaults {
            scale: Some(hi_f),
            start_scale: None,
            end_scale: None,
        }
    }
}

/// Color filter defaults: `(preferred_preset_id, intensity)`.
pub fn resolved_filter_defaults(effective: &EffectiveEditingStyle) -> (Option<String>, f64) {
    let preset = effective.preferences.preferred_color_preset.clone();
    let intensity = effective
        .preferences
        .filter_intensity
        .map(f64::from)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    (preset, intensity)
}

/// Voice polish target LUFS default when omitted.
pub fn resolved_voice_lufs_default(effective: &EffectiveEditingStyle) -> Option<f64> {
    effective.preferences.voice_target_lufs
}
