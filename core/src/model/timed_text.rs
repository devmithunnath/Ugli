use super::{ModelError, source::Source};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum TextFamily {
    Sans,
    Mono,
    Serif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum TextAlignment {
    Left,
    Center,
    Right,
}

fn default_background_rgb() -> u32 {
    0x0e1012
}
fn default_corner_radius() -> f64 {
    8.0
}
fn default_line_spacing() -> f64 {
    1.18
}
fn default_shadow_blur() -> f64 {
    8.0
}
fn default_shadow_offset_y() -> f64 {
    3.0
}
fn default_one() -> f64 {
    1.0
}

fn deserialize_optional_json_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Some(other) => serde_json::to_string(&other)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TimedTextStyle {
    pub family: TextFamily,
    pub weight: u16,
    pub size: f64,
    pub foreground_rgb: u32,
    pub alignment: TextAlignment,
    pub background_opacity: f64,
    #[serde(default = "default_background_rgb")]
    #[cfg_attr(feature = "ffi", uniffi(default = 0x0e1012))]
    pub background_rgb: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub stroke_rgb: Option<u32>,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub stroke_width: f64,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub shadow_opacity: f64,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub uppercase: bool,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub letter_spacing: f64,
    #[serde(default = "default_corner_radius")]
    #[cfg_attr(feature = "ffi", uniffi(default = 8.0))]
    pub corner_radius: f64,
    /// Optional bundled `SIL OFL-1.1` creator font ID (e.g. `"font.space_grotesk"`, `"font.anton"`)
    /// or validated custom brand font slug (`"font.custom.<slug>"`). Falls back to `family` when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "fontId")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub font_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub italic: bool,
    #[serde(default = "default_line_spacing", alias = "lineSpacing")]
    #[cfg_attr(feature = "ffi", uniffi(default = 1.18))]
    pub line_spacing: f64,
    #[serde(default, alias = "shadowRgb")]
    #[cfg_attr(feature = "ffi", uniffi(default = 0))]
    pub shadow_rgb: u32,
    #[serde(default = "default_shadow_blur", alias = "shadowBlur")]
    #[cfg_attr(feature = "ffi", uniffi(default = 8.0))]
    pub shadow_blur: f64,
    #[serde(default, alias = "shadowOffsetX")]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub shadow_offset_x: f64,
    #[serde(default = "default_shadow_offset_y", alias = "shadowOffsetY")]
    #[cfg_attr(feature = "ffi", uniffi(default = 3.0))]
    pub shadow_offset_y: f64,
}

impl TimedTextStyle {
    /// Resolves the canonical bundled/custom font ID, mapping legacy `TextFamily` when `font_id` is `None`.
    pub fn resolved_font_id(&self) -> String {
        if let Some(raw) = self
            .font_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(canon) = crate::typography::canonical_font_id(raw) {
                return canon;
            }
            return raw.to_owned();
        }
        match self.family {
            TextFamily::Sans => "font.inter".into(),
            TextFamily::Mono => "font.jetbrains_mono".into(),
            TextFamily::Serif => "font.merriweather".into(),
        }
    }

    /// Resolves the canonical `cosmic-text` / CSS font family display name.
    pub fn resolved_font_family(&self) -> String {
        if let Some(raw) = self
            .font_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(fam) = crate::typography::canonical_font_family_name(raw)
        {
            return fam;
        }
        match self.family {
            TextFamily::Sans => "Inter".into(),
            TextFamily::Mono => "JetBrains Mono".into(),
            TextFamily::Serif => "Merriweather".into(),
        }
    }
}

impl Default for TimedTextStyle {
    fn default() -> Self {
        Self {
            family: TextFamily::Sans,
            weight: 600,
            size: 62.0,
            foreground_rgb: 0xfff8eb,
            alignment: TextAlignment::Left,
            background_opacity: 0.78,
            background_rgb: default_background_rgb(),
            stroke_rgb: None,
            stroke_width: 0.0,
            shadow_opacity: 0.0,
            uppercase: false,
            letter_spacing: 0.0,
            corner_radius: default_corner_radius(),
            font_id: None,
            italic: false,
            line_spacing: default_line_spacing(),
            shadow_rgb: 0x000000,
            shadow_blur: default_shadow_blur(),
            shadow_offset_x: 0.0,
            shadow_offset_y: default_shadow_offset_y(),
        }
    }
}

/// Curated CapCut-style text template preset owned by Rust core (D53).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TextTemplatePreset {
    pub id: String,
    pub name: String,
    pub category: String,
    pub sample_text: String,
    pub default_x: f64,
    pub default_y: f64,
    pub default_width: f64,
    pub style: TimedTextStyle,
}

/// Built-in cross-platform text template catalog shared by UI, Agent, and MCP.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn builtin_text_templates() -> Vec<TextTemplatePreset> {
    vec![
        TextTemplatePreset {
            id: "viral_hook_bold".into(),
            name: "Viral Hook".into(),
            category: "Trending".into(),
            sample_text: "STOP SCROLLING".into(),
            default_x: 0.12,
            default_y: 0.14,
            default_width: 0.76,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 700,
                size: 76.0,
                foreground_rgb: 0xFFFFFF,
                alignment: TextAlignment::Center,
                background_opacity: 0.0,
                background_rgb: 0x09090B,
                stroke_rgb: Some(0x09090B),
                stroke_width: 5.0,
                shadow_opacity: 0.75,
                uppercase: true,
                letter_spacing: 1.5,
                corner_radius: 10.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "pulp_highlight_pill".into(),
            name: "Pulp Pill".into(),
            category: "Trending".into(),
            sample_text: "KEY TAKEAWAY".into(),
            default_x: 0.16,
            default_y: 0.18,
            default_width: 0.68,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 700,
                size: 58.0,
                foreground_rgb: 0x09090B,
                alignment: TextAlignment::Center,
                background_opacity: 0.96,
                background_rgb: 0xFF5500,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.35,
                uppercase: true,
                letter_spacing: 1.0,
                corner_radius: 16.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "yellow_pop_caption".into(),
            name: "Yellow Pop".into(),
            category: "Trending".into(),
            sample_text: "WATCH THIS".into(),
            default_x: 0.12,
            default_y: 0.72,
            default_width: 0.76,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 700,
                size: 72.0,
                foreground_rgb: 0xFACC15,
                alignment: TextAlignment::Center,
                background_opacity: 0.0,
                background_rgb: 0x09090B,
                stroke_rgb: Some(0x09090B),
                stroke_width: 6.0,
                shadow_opacity: 0.85,
                uppercase: true,
                letter_spacing: 1.2,
                corner_radius: 8.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "neon_lime_punch".into(),
            name: "Neon Punch".into(),
            category: "Trending".into(),
            sample_text: "3X FASTER".into(),
            default_x: 0.15,
            default_y: 0.22,
            default_width: 0.70,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 700,
                size: 68.0,
                foreground_rgb: 0xB9F26B,
                alignment: TextAlignment::Center,
                background_opacity: 0.82,
                background_rgb: 0x0C4714,
                stroke_rgb: Some(0x09090B),
                stroke_width: 2.0,
                shadow_opacity: 0.55,
                uppercase: true,
                letter_spacing: 1.5,
                corner_radius: 14.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "clean_studio_title".into(),
            name: "Clean Studio".into(),
            category: "Basic".into(),
            sample_text: "Title text".into(),
            default_x: 0.10,
            default_y: 0.12,
            default_width: 0.80,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 600,
                size: 62.0,
                foreground_rgb: 0xFBE8C2,
                alignment: TextAlignment::Left,
                background_opacity: 0.78,
                background_rgb: 0x0E1012,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.30,
                uppercase: false,
                letter_spacing: 0.0,
                corner_radius: 10.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "minimal_shadow".into(),
            name: "Minimal".into(),
            category: "Basic".into(),
            sample_text: "Clean subtitle".into(),
            default_x: 0.12,
            default_y: 0.78,
            default_width: 0.76,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 600,
                size: 52.0,
                foreground_rgb: 0xFFFFFF,
                alignment: TextAlignment::Center,
                background_opacity: 0.0,
                background_rgb: 0x09090B,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.85,
                uppercase: false,
                letter_spacing: 0.2,
                corner_radius: 6.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "editorial_serif".into(),
            name: "Editorial".into(),
            category: "Title".into(),
            sample_text: "Chapter One".into(),
            default_x: 0.12,
            default_y: 0.38,
            default_width: 0.76,
            style: TimedTextStyle {
                family: TextFamily::Serif,
                weight: 700,
                size: 74.0,
                foreground_rgb: 0xFBE8C2,
                alignment: TextAlignment::Center,
                background_opacity: 0.52,
                background_rgb: 0x09090B,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.50,
                uppercase: false,
                letter_spacing: 0.6,
                corner_radius: 12.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "chapter_badge".into(),
            name: "Chapter Card".into(),
            category: "Title".into(),
            sample_text: "01 · INTRO".into(),
            default_x: 0.06,
            default_y: 0.08,
            default_width: 0.44,
            style: TimedTextStyle {
                family: TextFamily::Mono,
                weight: 700,
                size: 46.0,
                foreground_rgb: 0xFBE8C2,
                alignment: TextAlignment::Left,
                background_opacity: 0.90,
                background_rgb: 0x171921,
                stroke_rgb: Some(0xFF5500),
                stroke_width: 1.5,
                shadow_opacity: 0.40,
                uppercase: true,
                letter_spacing: 2.0,
                corner_radius: 10.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "lower_third_pro".into(),
            name: "Lower Third".into(),
            category: "Callout".into(),
            sample_text: "Alex Rivera · Founder".into(),
            default_x: 0.06,
            default_y: 0.78,
            default_width: 0.56,
            style: TimedTextStyle {
                family: TextFamily::Sans,
                weight: 600,
                size: 44.0,
                foreground_rgb: 0xFFFFFF,
                alignment: TextAlignment::Left,
                background_opacity: 0.86,
                background_rgb: 0x121318,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.45,
                uppercase: false,
                letter_spacing: 0.2,
                corner_radius: 10.0,
                ..TimedTextStyle::default()
            },
        },
        TextTemplatePreset {
            id: "mono_callout".into(),
            name: "Code Callout".into(),
            category: "Callout".into(),
            sample_text: "⌘K · RUN AGENT".into(),
            default_x: 0.08,
            default_y: 0.12,
            default_width: 0.50,
            style: TimedTextStyle {
                family: TextFamily::Mono,
                weight: 700,
                size: 46.0,
                foreground_rgb: 0x7DD3FC,
                alignment: TextAlignment::Left,
                background_opacity: 0.88,
                background_rgb: 0x0E0F13,
                stroke_rgb: None,
                stroke_width: 0.0,
                shadow_opacity: 0.40,
                uppercase: false,
                letter_spacing: 0.8,
                corner_radius: 8.0,
                ..TimedTextStyle::default()
            },
        },
    ]
}

pub fn find_text_template(id: &str) -> Option<TextTemplatePreset> {
    builtin_text_templates().into_iter().find(|t| t.id == id)
}

/// Source-local or sequence-clock half-open times. Position and wrap width are fractions of the output canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TimedText {
    pub id: String,
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub start_flicks: i64,
    #[serde(default)]
    pub end_flicks: i64,
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub style: TimedTextStyle,
    /// Optional sequence instance ID restricting this overlay to a single occurrence
    /// when a source interval is replayed multiple times (e.g., opening proof vs final proof).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub instance_id: Option<String>,
    /// Optional human-readable semantic label (e.g. "Hook Headline", "Feature Callout").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub label: Option<String>,
    /// Composite this text behind the segmented foreground speaker (`VNGeneratePersonSegmentationRequest` / ONNX matting).
    #[serde(default, alias = "behindSubject")]
    #[cfg_attr(feature = "ffi", uniffi(default = false))]
    pub behind_subject: bool,
    /// Optional sequence-clock start (`Edited Preview` clock) allowing titles to freely span across multi-clip cuts (`LITE-07`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "editedStartFlicks"
    )]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub edited_start_flicks: Option<i64>,
    /// Optional sequence-clock end (`Edited Preview` clock) allowing titles to freely span across multi-clip cuts (`LITE-07`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "editedEndFlicks"
    )]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub edited_end_flicks: Option<i64>,
    /// Optional transcript word UUID anchoring this text overlay's start time to a spoken word (`LITE-07`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "anchoredWordId"
    )]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub anchored_word_id: Option<String>,
    #[serde(default = "default_one")]
    #[cfg_attr(feature = "ffi", uniffi(default = 1.0))]
    pub scale: f64,
    #[serde(default, alias = "rotationDeg")]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub rotation_deg: f64,
    #[serde(default = "default_one")]
    #[cfg_attr(feature = "ffi", uniffi(default = 1.0))]
    pub opacity: f64,
    /// Optional entrance animation preset ID (`anim.fade_in`, `anim.pop`, `anim.spring`, `anim.typewriter`, `anim.word_stagger`, etc.).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "entrancePreset"
    )]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub entrance_preset: Option<String>,
    /// Optional exit animation preset ID (`anim.fade_out`, `anim.slide_out`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "exitPreset")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub exit_preset: Option<String>,
    /// Optional continuous/emphasis animation preset ID (`anim.pulse`, `anim.shake`).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "loopPreset")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub loop_preset: Option<String>,
    /// Optional JSON object string carrying structured preset parameters (`durationMs`, `easing`, `stiffness`, `cps`, etc.).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "animationParamsJson",
        alias = "animationParams",
        deserialize_with = "deserialize_optional_json_string"
    )]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub animation_params_json: Option<String>,
}

impl Default for TimedText {
    fn default() -> Self {
        Self {
            id: String::new(),
            source_id: String::new(),
            start_flicks: 0,
            end_flicks: 0,
            text: String::new(),
            x: 0.10,
            y: 0.12,
            width: 0.80,
            style: TimedTextStyle::default(),
            instance_id: None,
            label: None,
            behind_subject: false,
            edited_start_flicks: None,
            edited_end_flicks: None,
            anchored_word_id: None,
            scale: 1.0,
            rotation_deg: 0.0,
            opacity: 1.0,
            entrance_preset: None,
            exit_preset: None,
            loop_preset: None,
            animation_params_json: None,
        }
    }
}

fn validate_optional_font_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 120 || trimmed.chars().any(char::is_control) {
        return false;
    }
    if crate::typography::canonical_font_id(trimmed).is_some() {
        return true;
    }
    if let Some(slug) = trimmed.strip_prefix("font.custom.") {
        return !slug.is_empty()
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    }
    false
}

fn validate_optional_anim_preset(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return true;
    }
    crate::render::timed_text::canonical_text_animation_id(trimmed).is_some()
}

impl TimedText {
    /// Normalizes `style.font_id` and `entrance_preset`/`exit_preset`/`loop_preset` in place to
    /// canonical `"font.*"` and `"anim.*"` IDs (clearing `"none"`/`""` presets to `None`).
    pub fn normalize_canonical_ids(&mut self) {
        if let Some(raw_fid) = self.style.font_id.take() {
            let trimmed = raw_fid.trim();
            if !trimmed.is_empty() {
                self.style.font_id = Some(
                    crate::typography::canonical_font_id(trimmed)
                        .unwrap_or_else(|| trimmed.to_owned()),
                );
            }
        }
        for slot in [
            &mut self.entrance_preset,
            &mut self.exit_preset,
            &mut self.loop_preset,
        ] {
            if let Some(raw_p) = slot.take() {
                let trimmed = raw_p.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
                    *slot = Some(
                        crate::render::timed_text::canonical_text_animation_id(trimmed)
                            .map(str::to_owned)
                            .unwrap_or_else(|| trimmed.to_owned()),
                    );
                }
            }
        }
    }

    /// Returns `true` when this overlay is scheduled directly on the Edited Sequence Clock
    /// (decoupled from any single source clip's duration).
    pub fn is_sequence_clock(&self) -> bool {
        self.edited_start_flicks.is_some() || self.edited_end_flicks.is_some()
    }

    /// Nominal duration in flicks (using sequence-clock bounds when present, else source-local bounds).
    pub fn nominal_duration_flicks(&self) -> i64 {
        if let (Some(es), Some(ee)) = (self.edited_start_flicks, self.edited_end_flicks) {
            ee.saturating_sub(es).max(0)
        } else {
            self.end_flicks.saturating_sub(self.start_flicks).max(0)
        }
    }

    /// Resolves half-open `(edited_start_flicks, edited_end_flicks)` windows on the Edited Sequence Clock:
    /// 1. If `anchored_word_id` matches a surviving transcript word, anchors start to that word's edited onset
    ///    and preserves `nominal_duration_flicks()`.
    /// 2. Else if `edited_start_flicks` and `edited_end_flicks` are set, returns `vec![(es, ee)]` directly
    ///    (spanning freely across multi-clip cuts!).
    /// 3. Else projects classic `(source_id, start_flicks..end_flicks)` through `TimelineMap`.
    pub fn resolved_edited_windows_flicks(
        &self,
        project: &super::project::Project,
        cuts: &crate::cutlist::CutList,
        words: &[super::word::Word],
    ) -> Vec<(i64, i64)> {
        use crate::model::slate::SlatePosition;
        use crate::time::FLICKS_PER_SECOND;

        let map = crate::cutlist::mapping::TimelineMap::for_project(project, cuts).ok();
        let dur = self.nominal_duration_flicks();
        let has_speeds = !project.speed_segments.is_empty();
        let speed_clock = if has_speeds {
            crate::cutlist::kept::RenderedTimelineClock::build(project, cuts).ok()
        } else {
            None
        };
        let intro_slate_count = project
            .slate_clips
            .iter()
            .filter(|s| s.position == SlatePosition::Start)
            .count();
        let body_origin_ms = speed_clock
            .as_ref()
            .and_then(|c| c.segments.get(intro_slate_count))
            .map(|s| s.rendered_start_ms)
            .unwrap_or(0.0);

        if let Some(wid) = self
            .anchored_word_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && dur > 0
            && let Some(word) = words
                .iter()
                .find(|w| w.word_id() == wid || w.id.as_deref() == Some(wid))
        {
            if let Some(ref clock) = speed_clock {
                let src_str = word.source_id.as_uuid().to_string();
                let wf = word.range.start().0;
                let we = word.range.end().0;
                if let Some(seg) = clock.segments.iter().skip(intro_slate_count).find(|s| {
                    s.source_id == word.source_id
                        && s.source_end_flicks > s.source_start_flicks
                        && self
                            .instance_id
                            .as_ref()
                            .is_none_or(|iid| s.instance_id.as_ref() == Some(iid))
                        && we > s.source_start_flicks
                        && wf < s.source_end_flicks
                }) {
                    let clamped_wf = wf.clamp(seg.source_start_flicks, seg.source_end_flicks);
                    let offset_ms = crate::model::speed::speed_adjusted_duration_ms(
                        &src_str,
                        seg.source_start_flicks,
                        clamped_wf,
                        &project.speed_segments,
                    )
                    .max(0.0);
                    let body_ms = (seg.rendered_start_ms + offset_ms - body_origin_ms).max(0.0);
                    let start = ((body_ms / 1000.0) * (FLICKS_PER_SECOND as f64)).round() as i64;
                    return vec![(start, start.saturating_add(dur))];
                }
                return Vec::new();
            }
            if let Some(ref tl_map) = map {
                let src_str = word.source_id.as_uuid().to_string();
                let word_intervals = tl_map.review_clock().title_intervals_scoped(
                    &src_str,
                    word.range.start().0,
                    word.range.end().0,
                    self.instance_id.clone(),
                    true,
                );
                if let Some(first) = word_intervals.first() {
                    let start = first.edited_offset.max(0);
                    return vec![(start, start.saturating_add(dur))];
                }
            }
            // Anchored word exists in transcript but was cut out of Edited Preview -> auto-hide!
            return Vec::new();
        }
        if let (Some(es), Some(ee)) = (self.edited_start_flicks, self.edited_end_flicks) {
            if ee > es && es >= 0 {
                return vec![(es, ee)];
            }
            return Vec::new();
        }
        if let Some(ref clock) = speed_clock {
            let mut out = Vec::new();
            for seg in clock.segments.iter().skip(intro_slate_count) {
                if seg.source_end_flicks <= seg.source_start_flicks {
                    continue;
                }
                if seg.source_id.as_uuid().to_string() != self.source_id {
                    continue;
                }
                if self
                    .instance_id
                    .as_ref()
                    .is_some_and(|iid| seg.instance_id.as_ref() != Some(iid))
                {
                    continue;
                }
                let ov_s = self.start_flicks.max(seg.source_start_flicks);
                let ov_e = self.end_flicks.min(seg.source_end_flicks);
                if ov_e <= ov_s {
                    continue;
                }
                let s_off_ms = crate::model::speed::speed_adjusted_duration_ms(
                    &self.source_id,
                    seg.source_start_flicks,
                    ov_s,
                    &project.speed_segments,
                )
                .max(0.0);
                let e_off_ms = crate::model::speed::speed_adjusted_duration_ms(
                    &self.source_id,
                    seg.source_start_flicks,
                    ov_e,
                    &project.speed_segments,
                )
                .max(s_off_ms);
                let ed_s_ms = (seg.rendered_start_ms + s_off_ms - body_origin_ms).max(0.0);
                let ed_e_ms = (seg.rendered_start_ms + e_off_ms - body_origin_ms).max(ed_s_ms);
                let ed_s = ((ed_s_ms / 1000.0) * (FLICKS_PER_SECOND as f64)).round() as i64;
                let ed_e = ((ed_e_ms / 1000.0) * (FLICKS_PER_SECOND as f64)).round() as i64;
                if ed_e > ed_s {
                    out.push((ed_s, ed_e));
                }
            }
            return out;
        }
        if let Some(tl_map) = map {
            return tl_map
                .review_clock()
                .title_intervals_scoped(
                    &self.source_id,
                    self.start_flicks,
                    self.end_flicks,
                    self.instance_id.clone(),
                    true,
                )
                .into_iter()
                .filter_map(|iv| {
                    let span = iv.end.saturating_sub(iv.start);
                    (span > 0).then_some((iv.edited_offset, iv.edited_offset.saturating_add(span)))
                })
                .collect();
        }
        Vec::new()
    }

    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if !uuid::Uuid::parse_str(&self.id).is_ok_and(|id| id.to_string() == self.id)
            || self.text.trim().is_empty()
        {
            return Err(ModelError::Invalid(
                "invalid text identity or empty content",
            ));
        }
        if self.is_sequence_clock() {
            let (Some(es), Some(ee)) = (self.edited_start_flicks, self.edited_end_flicks) else {
                return Err(ModelError::Invalid(
                    "sequence-clock text requires both edited_start_flicks and edited_end_flicks",
                ));
            };
            let max_span = 4 * 3600 * crate::time::FLICKS_PER_SECOND;
            let max_clock = 24 * 3600 * crate::time::FLICKS_PER_SECOND;
            if es < 0 || ee <= es || ee > max_clock || ee.saturating_sub(es) > max_span {
                return Err(ModelError::Invalid(
                    "sequence-clock text interval is invalid",
                ));
            }
            if !self.source_id.is_empty()
                && !sources
                    .iter()
                    .any(|s| s.id.as_uuid().to_string() == self.source_id)
            {
                return Err(ModelError::Invalid("unknown text source"));
            }
        } else {
            let source = sources
                .iter()
                .find(|s| s.id.as_uuid().to_string() == self.source_id)
                .ok_or(ModelError::Invalid("unknown text source"))?;
            if self.start_flicks < 0
                || self.end_flicks <= self.start_flicks
                || self.end_flicks > source.duration.0
            {
                return Err(ModelError::Invalid("text interval outside its source"));
            }
        }
        if let Some(ref wid) = self.anchored_word_id
            && (wid.trim().is_empty() || wid.len() > 128 || wid.chars().any(char::is_control))
        {
            return Err(ModelError::Invalid("invalid anchored word ID"));
        }
        if !(0.06..=1.0).contains(&self.width)
            || !(-1.0..=1.0).contains(&self.x)
            || !(-1.0..=1.0).contains(&self.y)
            || !self.scale.is_finite()
            || !(0.1..=8.0).contains(&self.scale)
            || !self.rotation_deg.is_finite()
            || !(-3600.0..=3600.0).contains(&self.rotation_deg)
            || !self.opacity.is_finite()
            || !(0.0..=1.0).contains(&self.opacity)
            || !self.style.size.is_finite()
            || !(16.0..=220.0).contains(&self.style.size)
            || !(100..=900).contains(&self.style.weight)
            || !self.style.weight.is_multiple_of(100)
            || self.style.foreground_rgb > 0xffffff
            || !self.style.background_opacity.is_finite()
            || !(0.0..=1.0).contains(&self.style.background_opacity)
            || self.style.background_rgb > 0xffffff
            || self.style.stroke_rgb.is_some_and(|rgb| rgb > 0xffffff)
            || !self.style.stroke_width.is_finite()
            || !(0.0..=16.0).contains(&self.style.stroke_width)
            || !self.style.shadow_opacity.is_finite()
            || !(0.0..=1.0).contains(&self.style.shadow_opacity)
            || self.style.shadow_rgb > 0xffffff
            || !self.style.shadow_blur.is_finite()
            || !(0.0..=80.0).contains(&self.style.shadow_blur)
            || !self.style.shadow_offset_x.is_finite()
            || !(-64.0..=64.0).contains(&self.style.shadow_offset_x)
            || !self.style.shadow_offset_y.is_finite()
            || !(-64.0..=64.0).contains(&self.style.shadow_offset_y)
            || !self.style.letter_spacing.is_finite()
            || !(-4.0..=24.0).contains(&self.style.letter_spacing)
            || !self.style.line_spacing.is_finite()
            || !(0.8..=3.0).contains(&self.style.line_spacing)
            || !self.style.corner_radius.is_finite()
            || !(0.0..=64.0).contains(&self.style.corner_radius)
        {
            return Err(ModelError::Invalid("invalid text geometry or style"));
        }
        if let Some(ref fid) = self.style.font_id
            && !validate_optional_font_id(fid)
        {
            return Err(ModelError::Invalid("unknown or invalid text font_id"));
        }
        for preset in [
            self.entrance_preset.as_deref(),
            self.exit_preset.as_deref(),
            self.loop_preset.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !validate_optional_anim_preset(preset) {
                return Err(ModelError::Invalid("unknown text animation preset"));
            }
        }
        if let Some(ref params_json) = self.animation_params_json
            && (params_json.len() > 16_384
                || !serde_json::from_str::<serde_json::Value>(params_json)
                    .is_ok_and(|v| v.is_object()))
        {
            return Err(ModelError::Invalid(
                "animation_params_json must be a JSON object <= 16 KiB",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum TextStackOrder {
    Preserve,
    Front,
    Back,
    Relative { neighbor_id: String, in_front: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextChange {
    pub before: Option<(usize, TimedText)>,
    pub after: Option<(usize, TimedText)>,
}

impl TextChange {
    /// Compare the edited object itself so unrelated background work cannot invalidate a drag.
    pub fn prepare(
        project: &super::project::Project,
        expected: Option<TimedText>,
        replacement: Option<TimedText>,
        order: TextStackOrder,
    ) -> Result<Self, ModelError> {
        let item = expected
            .as_ref()
            .or(replacement.as_ref())
            .ok_or(ModelError::Invalid("missing text"))?;
        if let Some(new) = &replacement {
            if new.id != item.id
                || (!item.is_sequence_clock()
                    && !new.is_sequence_clock()
                    && new.source_id != item.source_id)
            {
                return Err(ModelError::Invalid("text identity changed"));
            }
            new.validate(project.sources())?;
        }
        let current = project
            .timed_texts
            .iter()
            .enumerate()
            .find(|(_, t)| t.id == item.id);
        if current.map(|(_, t)| t) != expected.as_ref() {
            return Err(ModelError::Invalid("text changed during this edit"));
        }
        let tail = project.timed_texts.len() - usize::from(current.is_some());
        let index = match order {
            TextStackOrder::Preserve => current.map_or(tail, |(i, _)| i),
            TextStackOrder::Front => tail,
            TextStackOrder::Back => 0,
            TextStackOrder::Relative {
                neighbor_id,
                in_front,
            } => {
                let neighbor = project
                    .timed_texts
                    .iter()
                    .filter(|text| text.id != item.id)
                    .position(|text| text.id == neighbor_id)
                    .ok_or(ModelError::Invalid("text drop target is unavailable"))?;
                neighbor + usize::from(in_front)
            }
        };
        Ok(Self {
            before: current.zip(expected).map(|((i, _), t)| (i, t)),
            after: replacement.map(|t| (index, t)),
        })
    }

    pub fn apply(&self, items: &mut Vec<TimedText>, reverse: bool) {
        let (remove, insert) = if reverse {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        };
        if let Some((index, old)) = remove {
            debug_assert_eq!(items[*index].id, old.id);
            items.remove(*index);
        }
        if let Some((index, new)) = insert {
            items.insert(*index, new.clone());
        }
    }
}

/// A draft stays inside the selected source or kept selection, even at the last frame.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn draft_title_range(at: i64, boundary: i64) -> Option<super::recording_layout::PictureRange> {
    let start = at.max(0);
    let end = boundary.min(start.saturating_add(3 * crate::time::FLICKS_PER_SECOND));
    (start < end).then_some(super::recording_layout::PictureRange { start, end })
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn title_frame_range(
    text_start: i64,
    text_end: i64,
    span_start: i64,
    span_end: i64,
    fps: f64,
) -> Option<super::recording_layout::PictureRange> {
    if !fps.is_finite() || fps <= 0. {
        return None;
    }
    let frame = |t: i64| {
        ((t.saturating_sub(span_start) as f64 * fps / crate::time::FLICKS_PER_SECOND as f64) - 1e-9)
            .ceil() as i64
    };
    let start = frame(text_start.max(span_start));
    let end = frame(text_end.min(span_end));
    (start < end).then_some(super::recording_layout::PictureRange { start, end })
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TitleRasterInputs {
    pub reference_width: f64,
    pub reference_height: f64,
    pub width: u32,
    pub padding: f64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn title_raster_inputs(
    canvas_width: f64,
    canvas_height: f64,
    wrap_fraction: f64,
    font_size: f64,
) -> Option<TitleRasterInputs> {
    if [canvas_width, canvas_height, wrap_fraction, font_size]
        .iter()
        .any(|x| !x.is_finite() || *x <= 0.)
    {
        return None;
    }
    let scale = 1080. / canvas_width.min(canvas_height);
    let reference_width = (canvas_width * scale).round();
    let reference_height = (canvas_height * scale).round();
    Some(TitleRasterInputs {
        reference_width,
        reference_height,
        width: (reference_width * wrap_fraction).round().max(1.) as u32,
        padding: (font_size * 0.10).ceil().max(2.),
    })
}
