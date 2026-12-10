//! Pure-Rust sequence-clock `TimedText` motion evaluator and `cosmic-text` + `tiny-skia`
//! straight-alpha frame rasterizer (`LITE-07a` & `CRE-08b`).
//!
//! Consolidates:
//! - 12 measured `motionsmith` cubic-bezier easing curves,
//! - All 19 built-in text animation presets (`11` Tier 0 Native Rust + `8` Tier 1 HyperFrames),
//! - Frame-seek-deterministic closed-form spring, decaying bounce, pop, directional slide,
//!   sinusoidal pulse, deterministic shake, and `unicode-segmentation` grapheme-safe typewriter,
//! - Reference-scaled (`1080`-short-edge) rounded card, drop-shadow, outer stroke, and glyph
//!   fill rasterization with `demultiply()` straight-alpha RGBA8 output (`0` dark edge fringing).

use crate::model::timed_text::{TextAlignment, TimedText, title_raster_inputs};
use crate::typography::{ShapedTextMetrics, canonical_font_family_name, canonical_font_id};
use cosmic_text::{
    Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent,
    Weight, Wrap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, Path, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Transform,
};
use unicode_segmentation::UnicodeSegmentation;

/// 12 measured `motionsmith` cubic-bezier easing curves (`(x1, y1, x2, y2)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionsmithEasing {
    Linear,
    EaseOutCubic,
    EaseOutQuart,
    EaseOutQuint,
    EaseOutExpo,
    EaseInOutCubic,
    EaseInOutQuint,
    EaseInOutSine,
    EaseInCubic,
    EaseInExpo,
    BackPop,
    SnapDecel,
}

impl MotionsmithEasing {
    pub const ALL: [Self; 12] = [
        Self::Linear,
        Self::EaseOutCubic,
        Self::EaseOutQuart,
        Self::EaseOutQuint,
        Self::EaseOutExpo,
        Self::EaseInOutCubic,
        Self::EaseInOutQuint,
        Self::EaseInOutSine,
        Self::EaseInCubic,
        Self::EaseInExpo,
        Self::BackPop,
        Self::SnapDecel,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::EaseOutCubic => "ease_out_cubic",
            Self::EaseOutQuart => "ease_out_quart",
            Self::EaseOutQuint => "ease_out_quint",
            Self::EaseOutExpo => "ease_out_expo",
            Self::EaseInOutCubic => "ease_in_out_cubic",
            Self::EaseInOutQuint => "ease_in_out_quint",
            Self::EaseInOutSine => "ease_in_out_sine",
            Self::EaseInCubic => "ease_in_cubic",
            Self::EaseInExpo => "ease_in_expo",
            Self::BackPop => "back_pop",
            Self::SnapDecel => "snap_decel",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "linear" | "linear_stepped" => Some(Self::Linear),
            "ease_out" | "ease_out_cubic" | "out_cubic" => Some(Self::EaseOutCubic),
            "ease_out_quart" | "out_quart" => Some(Self::EaseOutQuart),
            "ease_out_quint" | "out_quint" => Some(Self::EaseOutQuint),
            "ease_out_expo" | "out_expo" | "expo_out" => Some(Self::EaseOutExpo),
            "ease_in_out" | "ease_in_out_cubic" | "in_out_cubic" => Some(Self::EaseInOutCubic),
            "ease_in_out_quint" | "in_out_quint" => Some(Self::EaseInOutQuint),
            "ease_in_out_sine" | "in_out_sine" => Some(Self::EaseInOutSine),
            "ease_in" | "ease_in_cubic" | "in_cubic" => Some(Self::EaseInCubic),
            "ease_in_expo" | "in_expo" => Some(Self::EaseInExpo),
            "back_pop" | "ease_out_back" | "out_back" => Some(Self::BackPop),
            "snap_decel" | "snap" => Some(Self::SnapDecel),
            _ => None,
        }
    }

    pub fn control_points(self) -> (f64, f64, f64, f64) {
        match self {
            Self::Linear => (0.0, 0.0, 1.0, 1.0),
            Self::EaseOutCubic => (0.33, 1.0, 0.68, 1.0),
            Self::EaseOutQuart => (0.25, 1.0, 0.50, 1.0),
            Self::EaseOutQuint => (0.22, 1.0, 0.36, 1.0),
            Self::EaseOutExpo => (0.16, 1.0, 0.30, 1.0),
            Self::EaseInOutCubic => (0.65, 0.0, 0.35, 1.0),
            Self::EaseInOutQuint => (0.83, 0.0, 0.17, 1.0),
            Self::EaseInOutSine => (0.37, 0.0, 0.63, 1.0),
            Self::EaseInCubic => (0.32, 0.0, 0.67, 0.0),
            Self::EaseInExpo => (0.70, 0.0, 0.84, 0.0),
            Self::BackPop => (0.34, 1.56, 0.64, 1.0),
            Self::SnapDecel => (0.08, 0.96, 0.20, 1.0),
        }
    }

    pub fn evaluate(self, t: f64) -> f64 {
        let (x1, y1, x2, y2) = self.control_points();
        evaluate_cubic_bezier(x1, y1, x2, y2, t)
    }
}

/// Evaluates a CSS / `motionsmith` cubic-bezier curve `(x1, y1, x2, y2)` at normalized time `t` (`0..=1`)
/// using Newton-Raphson iterations with guaranteed bisection fallback.
pub fn evaluate_cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    if !t.is_finite() || t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let cx = 3.0 * x1.clamp(0.0, 1.0);
    let bx = 3.0 * (x2.clamp(0.0, 1.0) - x1.clamp(0.0, 1.0)) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let sample_x = |u: f64| ((ax * u + bx) * u + cx) * u;
    let sample_dx = |u: f64| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let sample_y = |u: f64| ((ay * u + by) * u + cy) * u;

    let mut u = t;
    for _ in 0..8 {
        let err = sample_x(u) - t;
        if err.abs() < 1e-7 {
            return sample_y(u);
        }
        let deriv = sample_dx(u);
        if deriv.abs() < 1e-6 {
            break;
        }
        u = (u - err / deriv).clamp(0.0, 1.0);
    }

    let mut lo = 0.0;
    let mut hi = 1.0;
    u = t;
    for _ in 0..24 {
        let x = sample_x(u);
        if (x - t).abs() < 1e-7 {
            break;
        }
        if t > x {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u)
}

/// Authoritative descriptor for Ugli Core's 19 consolidated text animation presets (`Doc 23 §2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextAnimationPreset {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub ui_label: String,
    pub category: String,
    /// `0` = Native Rust (`tiny-skia` + `cosmic-text`), `1` = HyperFrames (`Anime.js` v4 + `Intl.Segmenter`).
    pub tier: u8,
    pub slot_hint: String,
    pub default_duration_ms: u32,
    pub default_easing: String,
    pub tags_csv: String,
    pub params_schema: Value,
}

/// Canonicalizes a preset ID, bare slug, or UI mockup label to one of the 19 `anim.<slug>` IDs.
pub fn canonical_text_animation_id(raw: &str) -> Option<&'static str> {
    let mut norm = raw.trim().to_ascii_lowercase();
    for suffix in [" (native)", " (kinetic hf)"] {
        if let Some(stripped) = norm.strip_suffix(suffix) {
            norm = stripped.trim().to_owned();
        }
    }
    match norm.as_str() {
        "anim.fade_in" | "fade_in" | "fade" | "clean fade in" => Some("anim.fade_in"),
        "anim.fade_out" | "fade_out" | "clean fade out" => Some("anim.fade_out"),
        "anim.slide_in" | "slide_in" | "slide_up" | "anim.slide_up" | "wipe_right"
        | "anim.wipe_right" | "fade + slide" | "fade + slide in" | "slide up reveal" => {
            Some("anim.slide_in")
        }
        "anim.slide_out" | "slide_out" | "slide_down_out" | "slide out" | "fade + slide out" => {
            Some("anim.slide_out")
        }
        "anim.pop" | "pop" | "pop bounce" | "pop overshoot" | "spring pop" => Some("anim.pop"),
        "anim.bounce" | "bounce" | "decaying bounce" | "drop_in" | "anim.drop_in"
        | "gravity drop in" => Some("anim.bounce"),
        "anim.spring" | "spring" | "spring physics" | "soft studio spring" => Some("anim.spring"),
        "anim.scale_reveal" | "scale_reveal" | "scale reveal" | "center scale reveal" => {
            Some("anim.scale_reveal")
        }
        "anim.typewriter" | "typewriter" | "crisp typewriter" => Some("anim.typewriter"),
        "anim.pulse"
        | "pulse"
        | "pulse_hold"
        | "anim.pulse_hold"
        | "pulse loop"
        | "emphasis pulse"
        | "subtle emphasis pulse" => Some("anim.pulse"),
        "anim.shake" | "shake" | "shake emphasis" | "impact shake" => Some("anim.shake"),
        "anim.word_stagger" | "word_stagger" | "word stagger" | "word-by-word stagger" => {
            Some("anim.word_stagger")
        }
        "anim.character_stagger"
        | "character_stagger"
        | "character stagger"
        | "grapheme character stagger" => Some("anim.character_stagger"),
        "anim.blur_reveal" | "blur_reveal" | "blur reveal" | "cinematic blur reveal" => {
            Some("anim.blur_reveal")
        }
        "anim.highlight_reveal"
        | "highlight_reveal"
        | "marker highlight"
        | "marker highlight sweep" => Some("anim.highlight_reveal"),
        "anim.mask_reveal" | "mask_reveal" | "mask line rise" | "baseline clip mask reveal" => {
            Some("anim.mask_reveal")
        }
        "anim.kinetic_typography"
        | "kinetic_typography"
        | "kinetic stack"
        | "multi-line kinetic stack" => Some("anim.kinetic_typography"),
        "anim.animated_underline"
        | "animated_underline"
        | "animated underline"
        | "hand-drawn underline stroke" => Some("anim.animated_underline"),
        "anim.number_counter"
        | "number_counter"
        | "number counter"
        | "rolling metric number counter" => Some("anim.number_counter"),
        _ => None,
    }
}

/// Returns all 19 consolidated text animation presets (`11` Tier 0 Native Rust + `8` Tier 1 HyperFrames).
pub fn builtin_text_animation_presets() -> Vec<TextAnimationPreset> {
    vec![
        TextAnimationPreset {
            id: "anim.fade_in".into(),
            slug: "fade_in".into(),
            name: "Clean Fade In".into(),
            ui_label: "Clean Fade In (Native)".into(),
            category: "minimal".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 260,
            default_easing: "ease_out_cubic".into(),
            tags_csv: "subtle,clean,fade,minimal,entrance".into(),
            params_schema: json!({"durationMs": {"type": "number", "default": 260}, "easing": {"type": "string", "default": "ease_out_cubic"}}),
        },
        TextAnimationPreset {
            id: "anim.fade_out".into(),
            slug: "fade_out".into(),
            name: "Clean Fade Out".into(),
            ui_label: "Clean Fade Out (Native)".into(),
            category: "minimal".into(),
            tier: 0,
            slot_hint: "exit".into(),
            default_duration_ms: 240,
            default_easing: "ease_in_cubic".into(),
            tags_csv: "subtle,clean,fade,minimal,exit".into(),
            params_schema: json!({"durationMs": {"type": "number", "default": 240}, "easing": {"type": "string", "default": "ease_in_cubic"}}),
        },
        TextAnimationPreset {
            id: "anim.slide_in".into(),
            slug: "slide_in".into(),
            name: "Fade + Slide In".into(),
            ui_label: "Fade + Slide (Native)".into(),
            category: "clean".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 280,
            default_easing: "ease_out_quint".into(),
            tags_csv: "slide,up,rise,side,lower_third,podcast,tag".into(),
            params_schema: json!({"direction": {"type": "string", "enum": ["up", "down", "left", "right"], "default": "up"}, "distanceNorm": {"type": "number", "default": 0.045}, "durationMs": {"type": "number", "default": 280}, "easing": {"type": "string", "default": "ease_out_quint"}}),
        },
        TextAnimationPreset {
            id: "anim.slide_out".into(),
            slug: "slide_out".into(),
            name: "Fade + Slide Out".into(),
            ui_label: "Slide Out (Native)".into(),
            category: "clean".into(),
            tier: 0,
            slot_hint: "exit".into(),
            default_duration_ms: 240,
            default_easing: "ease_in_cubic".into(),
            tags_csv: "slide,down,exit,clean,lower_third".into(),
            params_schema: json!({"direction": {"type": "string", "enum": ["up", "down", "left", "right"], "default": "down"}, "distanceNorm": {"type": "number", "default": 0.04}, "durationMs": {"type": "number", "default": 240}, "easing": {"type": "string", "default": "ease_in_cubic"}}),
        },
        TextAnimationPreset {
            id: "anim.pop".into(),
            slug: "pop".into(),
            name: "Pop Overshoot".into(),
            ui_label: "Pop Bounce (Native)".into(),
            category: "energetic".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 240,
            default_easing: "back_pop".into(),
            tags_csv: "pop,scale,overshoot,hook,punch,viral".into(),
            params_schema: json!({"overshoot": {"type": "number", "minimum": 1.02, "maximum": 1.30, "default": 1.08}, "durationMs": {"type": "number", "default": 240}}),
        },
        TextAnimationPreset {
            id: "anim.bounce".into(),
            slug: "bounce".into(),
            name: "Decaying Bounce".into(),
            ui_label: "Decaying Bounce (Native)".into(),
            category: "energetic".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 380,
            default_easing: "ease_out_quart".into(),
            tags_csv: "bounce,drop,gravity,hook,energetic".into(),
            params_schema: json!({"bounces": {"type": "integer", "minimum": 1, "maximum": 4, "default": 2}, "gravity": {"type": "number", "default": 1.0}, "durationMs": {"type": "number", "default": 380}}),
        },
        TextAnimationPreset {
            id: "anim.spring".into(),
            slug: "spring".into(),
            name: "Soft Studio Spring".into(),
            ui_label: "Spring Physics (Native)".into(),
            category: "product".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 420,
            default_easing: "snap_decel".into(),
            tags_csv: "spring,physics,saas,product,demo,callout".into(),
            params_schema: json!({"stiffness": {"type": "number", "default": 240.0}, "damping": {"type": "number", "default": 20.0}, "mass": {"type": "number", "default": 1.0}}),
        },
        TextAnimationPreset {
            id: "anim.scale_reveal".into(),
            slug: "scale_reveal".into(),
            name: "Center Scale Reveal".into(),
            ui_label: "Scale Reveal (Native)".into(),
            category: "bold".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 300,
            default_easing: "ease_out_expo".into(),
            tags_csv: "scale,zoom,reveal,headline,bold".into(),
            params_schema: json!({"fromScale": {"type": "number", "default": 0.82}, "origin": {"type": "string", "default": "center"}, "durationMs": {"type": "number", "default": 300}, "easing": {"type": "string", "default": "ease_out_expo"}}),
        },
        TextAnimationPreset {
            id: "anim.typewriter".into(),
            slug: "typewriter".into(),
            name: "Crisp Typewriter".into(),
            ui_label: "Typewriter (Native)".into(),
            category: "editorial".into(),
            tier: 0,
            slot_hint: "entrance".into(),
            default_duration_ms: 650,
            default_easing: "linear".into(),
            tags_csv: "typewriter,code,terminal,tech,grapheme".into(),
            params_schema: json!({"cps": {"type": "number", "default": 28.0}, "showCursor": {"type": "boolean", "default": false}, "cursorChar": {"type": "string", "default": "▋"}}),
        },
        TextAnimationPreset {
            id: "anim.pulse".into(),
            slug: "pulse".into(),
            name: "Emphasis Pulse".into(),
            ui_label: "Pulse Loop (Native)".into(),
            category: "emphasis".into(),
            tier: 0,
            slot_hint: "loop".into(),
            default_duration_ms: 500,
            default_easing: "ease_in_out_sine".into(),
            tags_csv: "pulse,cta,attention,loop,emphasis".into(),
            params_schema: json!({"intensity": {"type": "number", "default": 0.04}, "frequencyHz": {"type": "number", "default": 2.0}}),
        },
        TextAnimationPreset {
            id: "anim.shake".into(),
            slug: "shake".into(),
            name: "Impact Shake".into(),
            ui_label: "Shake Emphasis (Native)".into(),
            category: "energetic".into(),
            tier: 0,
            slot_hint: "loop".into(),
            default_duration_ms: 260,
            default_easing: "ease_out_cubic".into(),
            tags_csv: "shake,impact,viral,punch,emphasis".into(),
            params_schema: json!({"intensity": {"type": "number", "default": 0.012}, "frequencyHz": {"type": "number", "default": 22.0}, "seed": {"type": "integer", "default": 7}}),
        },
        TextAnimationPreset {
            id: "anim.word_stagger".into(),
            slug: "word_stagger".into(),
            name: "Word-by-Word Stagger".into(),
            ui_label: "Word Stagger (Kinetic HF)".into(),
            category: "kinetic".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 520,
            default_easing: "ease_out_expo".into(),
            tags_csv: "word,stagger,kinetic,reel,hyperframes".into(),
            params_schema: json!({"staggerMs": {"type": "number", "default": 55}, "yOffsetPx": {"type": "number", "default": 24}, "durationMs": {"type": "number", "default": 520}, "easing": {"type": "string", "default": "ease_out_expo"}}),
        },
        TextAnimationPreset {
            id: "anim.character_stagger".into(),
            slug: "character_stagger".into(),
            name: "Grapheme Character Stagger".into(),
            ui_label: "Character Stagger (Kinetic HF)".into(),
            category: "kinetic".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 580,
            default_easing: "ease_out_expo".into(),
            tags_csv: "character,letter,stagger,emoji,grapheme".into(),
            params_schema: json!({"staggerMs": {"type": "number", "default": 24}, "mode": {"type": "string", "enum": ["rise", "rotate", "wave"], "default": "rise"}, "easing": {"type": "string", "default": "ease_out_expo"}}),
        },
        TextAnimationPreset {
            id: "anim.blur_reveal".into(),
            slug: "blur_reveal".into(),
            name: "Cinematic Blur Reveal".into(),
            ui_label: "Blur Reveal (Kinetic HF)".into(),
            category: "cinematic".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 480,
            default_easing: "ease_out_quart".into(),
            tags_csv: "blur,cinematic,focus,story,luxury".into(),
            params_schema: json!({"maxBlurPx": {"type": "number", "default": 14}, "by": {"type": "string", "enum": ["word", "char", "line"], "default": "word"}, "durationMs": {"type": "number", "default": 480}}),
        },
        TextAnimationPreset {
            id: "anim.highlight_reveal".into(),
            slug: "highlight_reveal".into(),
            name: "Marker Highlight Sweep".into(),
            ui_label: "Marker Highlight (Kinetic HF)".into(),
            category: "educational".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 450,
            default_easing: "ease_out_cubic".into(),
            tags_csv: "highlight,marker,explainer,pill,educational".into(),
            params_schema: json!({"highlightColor": {"type": "string", "default": "#FF5500"}, "slantDeg": {"type": "number", "default": -3.0}, "wipeMs": {"type": "number", "default": 450}}),
        },
        TextAnimationPreset {
            id: "anim.mask_reveal".into(),
            slug: "mask_reveal".into(),
            name: "Baseline Clip Mask Reveal".into(),
            ui_label: "Mask Line Rise (Kinetic HF)".into(),
            category: "editorial".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 420,
            default_easing: "ease_out_quint".into(),
            tags_csv: "mask,editorial,clean,luxury,line".into(),
            params_schema: json!({"angleDeg": {"type": "number", "default": 0.0}, "staggerMs": {"type": "number", "default": 70}, "easing": {"type": "string", "default": "ease_out_quint"}}),
        },
        TextAnimationPreset {
            id: "anim.kinetic_typography".into(),
            slug: "kinetic_typography".into(),
            name: "Multi-Line Kinetic Stack".into(),
            ui_label: "Kinetic Stack (Kinetic HF)".into(),
            category: "kinetic".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 900,
            default_easing: "snap_decel".into(),
            tags_csv: "kinetic,typography,viral,hook,stack".into(),
            params_schema: json!({"layout": {"type": "string", "enum": ["stack_fit", "slam_grid"], "default": "stack_fit"}, "accentColor": {"type": "string", "default": "#FF5500"}, "beatSync": {"type": "boolean", "default": true}}),
        },
        TextAnimationPreset {
            id: "anim.animated_underline".into(),
            slug: "animated_underline".into(),
            name: "Hand-Drawn Underline Stroke".into(),
            ui_label: "Animated Underline (Kinetic HF)".into(),
            category: "educational".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 500,
            default_easing: "ease_out_cubic".into(),
            tags_csv: "underline,emphasis,teaching,stroke,svg".into(),
            params_schema: json!({"style": {"type": "string", "enum": ["brush", "double", "circle"], "default": "brush"}, "color": {"type": "string", "default": "#FF5500"}, "drawMs": {"type": "number", "default": 500}}),
        },
        TextAnimationPreset {
            id: "anim.number_counter".into(),
            slug: "number_counter".into(),
            name: "Rolling Metric Number Counter".into(),
            ui_label: "Number Counter (Kinetic HF)".into(),
            category: "data".into(),
            tier: 1,
            slot_hint: "kinetic".into(),
            default_duration_ms: 850,
            default_easing: "ease_out_expo".into(),
            tags_csv: "number,counter,stat,saas,chart,metric".into(),
            params_schema: json!({"from": {"type": "number", "default": 0}, "to": {"type": "number", "default": 100}, "prefix": {"type": "string", "default": ""}, "suffix": {"type": "string", "default": "%"}, "decimals": {"type": "integer", "default": 0}, "easing": {"type": "string", "default": "ease_out_expo"}}),
        },
    ]
}

pub fn find_text_animation_preset(raw: &str) -> Option<TextAnimationPreset> {
    let canon = canonical_text_animation_id(raw)?;
    builtin_text_animation_presets()
        .into_iter()
        .find(|p| p.id == canon)
}

/// Frame-seek-deterministic evaluated motion state for a `TimedText` at `elapsed_ms`.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatedTimedTextMotion {
    pub visible_text: String,
    pub offset_x_norm: f64,
    pub offset_y_norm: f64,
    pub scale_mult: f64,
    pub rotation_deg: f64,
    pub opacity: f64,
    pub requires_tier1_hyperframes: bool,
}

/// Closed-form damped harmonic oscillator $s(t)$ (`0 -> 1` with physical underdamped overshoot),
/// 100% deterministic at any arbitrary seek timestamp `t_sec >= 0`.
pub fn evaluate_closed_form_spring(t_sec: f64, stiffness: f64, damping: f64, mass: f64) -> f64 {
    if !t_sec.is_finite() || t_sec <= 0.0 {
        return 0.0;
    }
    let k = stiffness.clamp(10.0, 2_000.0);
    let c = damping.clamp(1.0, 400.0);
    let m = mass.clamp(0.05, 20.0);
    let omega0 = (k / m).sqrt();
    let zeta = c / (2.0 * (k * m).sqrt());

    if (zeta - 1.0).abs() < 1e-4 {
        1.0 - (1.0 + omega0 * t_sec) * (-omega0 * t_sec).exp()
    } else if zeta < 1.0 {
        let omega_d = omega0 * (1.0 - zeta * zeta).sqrt();
        let env = (-zeta * omega0 * t_sec).exp();
        let cos_term = (omega_d * t_sec).cos();
        let sin_term = (zeta * omega0 / omega_d) * (omega_d * t_sec).sin();
        1.0 - env * (cos_term + sin_term)
    } else {
        let root = (zeta * zeta - 1.0).sqrt();
        let r1 = -omega0 * (zeta - root);
        let r2 = -omega0 * (zeta + root);
        let c2 = -r1 / (r2 - r1);
        let c1 = 1.0 - c2;
        1.0 - (c1 * (r1 * t_sec).exp() + c2 * (r2 * t_sec).exp())
    }
}

/// Analytical multi-bounce landing curve (`0.7x` energy decay matching `sfx.motion.move_bounce`).
/// Returns vertical displacement fraction (`1.0` at $t = 0$, settling cleanly to `0.0` at $t = 1$).
pub fn evaluate_decaying_bounce_offset(progress_01: f64, bounces: u32) -> f64 {
    let t = progress_01.clamp(0.0, 1.0);
    if t >= 1.0 {
        return 0.0;
    }
    let n = bounces.clamp(1, 4);
    // Partition [0, 1] into initial fall `w0` + `n` parabolic arcs whose widths & heights decay by 0.7^k.
    let mut weights = Vec::with_capacity((n + 1) as usize);
    weights.push(1.0f64);
    let mut amp = 0.7f64;
    for _ in 0..n {
        weights.push(amp);
        amp *= 0.7;
    }
    let sum_w: f64 = weights.iter().sum();
    let mut cursor = 0.0f64;
    for (idx, w) in weights.iter().enumerate() {
        let seg_len = w / sum_w;
        let seg_end = cursor + seg_len;
        if t <= seg_end || idx + 1 == weights.len() {
            let local = ((t - cursor) / seg_len.max(1e-6)).clamp(0.0, 1.0);
            if idx == 0 {
                // Initial gravity fall from 1.0 -> 0.0
                return 1.0 - local * local;
            }
            let peak = 0.35 * 0.7f64.powi((idx - 1) as i32);
            // Parabolic arc 4 * u * (1 - u) peaking at `peak`
            return 4.0 * local * (1.0 - local) * peak;
        }
        cursor = seg_end;
    }
    0.0
}

fn parse_params(text: &TimedText) -> Value {
    text.animation_params_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| json!({}))
}

/// Evaluates deterministic `TimedText` transform, alpha, and grapheme-cluster-safe visible text
/// at `elapsed_ms` within `[0, total_duration_ms]`.
pub fn evaluate_timed_text_motion(
    text: &TimedText,
    elapsed_ms: f64,
    total_duration_ms: f64,
) -> EvaluatedTimedTextMotion {
    let params = parse_params(text);
    let base_display = if text.style.uppercase {
        text.text.to_uppercase()
    } else {
        text.text.clone()
    };

    let dur_ms = total_duration_ms.max(1.0);
    let t_ms = elapsed_ms.clamp(0.0, dur_ms);

    let mut visible_text = base_display.clone();
    let mut offset_x_norm = 0.0f64;
    let mut offset_y_norm = 0.0f64;
    let mut scale_mult = text.scale;
    let mut rotation_deg = text.rotation_deg;
    let mut alpha_mult = 1.0f64;
    let mut requires_tier1 = false;

    let ease_from_params = |fallback: MotionsmithEasing| -> MotionsmithEasing {
        params
            .get("easing")
            .and_then(Value::as_str)
            .and_then(MotionsmithEasing::parse)
            .unwrap_or(fallback)
    };

    // 1. Entrance / Kinetic preset
    if let Some(raw_in) = text
        .entrance_preset
        .as_deref()
        .and_then(canonical_text_animation_id)
    {
        if let Some(preset) = find_text_animation_preset(raw_in)
            && preset.tier == 1
        {
            requires_tier1 = true;
        }
        let default_in_ms = find_text_animation_preset(raw_in)
            .map(|p| f64::from(p.default_duration_ms))
            .unwrap_or(280.0);
        let in_dur_ms = params
            .get("durationMs")
            .and_then(Value::as_f64)
            .unwrap_or(default_in_ms)
            .clamp(30.0, dur_ms);
        let p = (t_ms / in_dur_ms).clamp(0.0, 1.0);

        match raw_in {
            "anim.fade_in" => {
                alpha_mult *= ease_from_params(MotionsmithEasing::EaseOutCubic).evaluate(p);
            }
            "anim.slide_in" => {
                let eased = ease_from_params(MotionsmithEasing::EaseOutQuint).evaluate(p);
                let dist = params
                    .get("distanceNorm")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.045)
                    .clamp(0.0, 0.5);
                let dir = params
                    .get("direction")
                    .and_then(Value::as_str)
                    .unwrap_or("up");
                let rem = 1.0 - eased;
                match dir {
                    "down" => offset_y_norm -= dist * rem,
                    "left" => offset_x_norm += dist * rem,
                    "right" => offset_x_norm -= dist * rem,
                    _ => offset_y_norm += dist * rem,
                }
                alpha_mult *= MotionsmithEasing::EaseOutCubic.evaluate((p * 1.35).min(1.0));
            }
            "anim.pop" => {
                let overshoot = params
                    .get("overshoot")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.08)
                    .clamp(1.02, 1.30);
                let pop_scale = if p < 0.62 {
                    let u = MotionsmithEasing::EaseOutCubic.evaluate(p / 0.62);
                    0.72 + (overshoot - 0.72) * u
                } else {
                    let u = MotionsmithEasing::EaseInOutSine.evaluate((p - 0.62) / 0.38);
                    overshoot + (1.0 - overshoot) * u
                };
                scale_mult *= pop_scale;
                alpha_mult *= MotionsmithEasing::EaseOutCubic.evaluate((p * 2.2).min(1.0));
            }
            "anim.bounce" => {
                let bounces = params
                    .get("bounces")
                    .and_then(Value::as_u64)
                    .unwrap_or(2)
                    .clamp(1, 4) as u32;
                let gravity = params
                    .get("gravity")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0)
                    .clamp(0.3, 3.0);
                let disp = evaluate_decaying_bounce_offset(p, bounces);
                offset_y_norm -= 0.075 * gravity.min(1.8) * disp;
                alpha_mult *= MotionsmithEasing::EaseOutCubic.evaluate((p * 2.5).min(1.0));
            }
            "anim.spring" => {
                let stiffness = params
                    .get("stiffness")
                    .and_then(Value::as_f64)
                    .unwrap_or(240.0);
                let damping = params
                    .get("damping")
                    .and_then(Value::as_f64)
                    .unwrap_or(20.0);
                let mass = params.get("mass").and_then(Value::as_f64).unwrap_or(1.0);
                let s = evaluate_closed_form_spring(t_ms / 1000.0, stiffness, damping, mass);
                scale_mult *= (0.78 + 0.22 * s).clamp(0.1, 2.5);
                offset_y_norm += 0.025 * (1.0 - s);
                alpha_mult *= (s.clamp(0.0, 1.0) * 1.4).min(1.0);
            }
            "anim.scale_reveal" => {
                let from_scale = params
                    .get("fromScale")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.82)
                    .clamp(0.1, 2.0);
                let eased = ease_from_params(MotionsmithEasing::EaseOutExpo).evaluate(p);
                scale_mult *= from_scale + (1.0 - from_scale) * eased;
                alpha_mult *= MotionsmithEasing::EaseOutCubic.evaluate((p * 1.4).min(1.0));
            }
            "anim.typewriter" => {
                let graphemes: Vec<&str> = base_display.graphemes(true).collect();
                let total_g = graphemes.len();
                if total_g > 0 {
                    let cps = params.get("cps").and_then(Value::as_f64);
                    let revealed = if let Some(rate) = cps.filter(|r| r.is_finite() && *r > 0.0) {
                        ((t_ms / 1000.0) * rate).floor() as usize + 1
                    } else {
                        ((p * total_g as f64).ceil() as usize).max(1)
                    }
                    .min(total_g);
                    visible_text = graphemes[..revealed].concat();
                    let show_cursor = params
                        .get("showCursor")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if show_cursor && revealed < total_g {
                        let cursor = params
                            .get("cursorChar")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("▋");
                        visible_text.push_str(cursor);
                    }
                }
            }
            "anim.pulse" => {
                let intensity = params
                    .get("intensity")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.04)
                    .clamp(0.0, 0.35);
                let freq = params
                    .get("frequencyHz")
                    .and_then(Value::as_f64)
                    .unwrap_or(2.0)
                    .clamp(0.2, 12.0);
                let wave = (std::f64::consts::TAU * freq * (t_ms / 1000.0)).sin();
                scale_mult *= 1.0 + intensity * 0.5 * (wave + 1.0);
            }
            "anim.shake" => {
                let (dx, dy, rot) = evaluate_deterministic_shake(t_ms, in_dur_ms, &params);
                offset_x_norm += dx;
                offset_y_norm += dy;
                rotation_deg += rot;
            }
            // Tier 1 HyperFrames presets also evaluate a crisp deterministic native preview fallback:
            "anim.number_counter" => {
                let from = params.get("from").and_then(Value::as_f64).unwrap_or(0.0);
                let to = params.get("to").and_then(Value::as_f64);
                if let Some(target) = to {
                    let eased = ease_from_params(MotionsmithEasing::EaseOutExpo).evaluate(p);
                    let cur = from + (target - from) * eased;
                    let decimals = params
                        .get("decimals")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .min(4) as usize;
                    let prefix = params.get("prefix").and_then(Value::as_str).unwrap_or("");
                    let suffix = params.get("suffix").and_then(Value::as_str).unwrap_or("");
                    visible_text = format!("{prefix}{cur:.decimals$}{suffix}");
                } else {
                    alpha_mult *= MotionsmithEasing::EaseOutExpo.evaluate(p);
                }
            }
            _ => {
                let eased = ease_from_params(MotionsmithEasing::EaseOutExpo).evaluate(p);
                alpha_mult *= eased;
                offset_y_norm += 0.025 * (1.0 - eased);
            }
        }
    }

    // 2. Continuous / Loop emphasis preset
    if let Some(raw_loop) = text
        .loop_preset
        .as_deref()
        .and_then(canonical_text_animation_id)
    {
        if let Some(preset) = find_text_animation_preset(raw_loop)
            && preset.tier == 1
        {
            requires_tier1 = true;
        }
        match raw_loop {
            "anim.pulse" => {
                let intensity = params
                    .get("intensity")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.04)
                    .clamp(0.0, 0.35);
                let freq = params
                    .get("frequencyHz")
                    .and_then(Value::as_f64)
                    .unwrap_or(2.0)
                    .clamp(0.2, 12.0);
                let wave = (std::f64::consts::TAU * freq * (t_ms / 1000.0)).sin();
                scale_mult *= 1.0 + intensity * wave;
            }
            "anim.shake" => {
                let (dx, dy, rot) = evaluate_deterministic_shake(t_ms, dur_ms, &params);
                offset_x_norm += dx;
                offset_y_norm += dy;
                rotation_deg += rot;
            }
            _ => {}
        }
    }

    // 3. Exit preset
    if let Some(raw_out) = text
        .exit_preset
        .as_deref()
        .and_then(canonical_text_animation_id)
    {
        if let Some(preset) = find_text_animation_preset(raw_out)
            && preset.tier == 1
        {
            requires_tier1 = true;
        }
        let default_out_ms = find_text_animation_preset(raw_out)
            .map(|p| f64::from(p.default_duration_ms))
            .unwrap_or(240.0);
        let out_dur_ms = params
            .get("exitDurationMs")
            .or_else(|| params.get("durationMs"))
            .and_then(Value::as_f64)
            .unwrap_or(default_out_ms)
            .clamp(30.0, dur_ms);
        let exit_start_ms = (dur_ms - out_dur_ms).max(0.0);
        if t_ms > exit_start_ms {
            let p_out = ((t_ms - exit_start_ms) / out_dur_ms).clamp(0.0, 1.0);
            match raw_out {
                "anim.fade_out" | "anim.fade_in" => {
                    let eased = MotionsmithEasing::EaseInCubic.evaluate(p_out);
                    alpha_mult *= (1.0 - eased).clamp(0.0, 1.0);
                }
                "anim.slide_out" | "anim.slide_in" => {
                    let eased = MotionsmithEasing::EaseInCubic.evaluate(p_out);
                    let dist = params
                        .get("distanceNorm")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.04)
                        .clamp(0.0, 0.5);
                    let dir = params
                        .get("exitDirection")
                        .or_else(|| params.get("direction"))
                        .and_then(Value::as_str)
                        .unwrap_or("down");
                    match dir {
                        "up" => offset_y_norm -= dist * eased,
                        "left" => offset_x_norm -= dist * eased,
                        "right" => offset_x_norm += dist * eased,
                        _ => offset_y_norm += dist * eased,
                    }
                    alpha_mult *= (1.0 - eased).clamp(0.0, 1.0);
                }
                "anim.scale_reveal" | "anim.pop" => {
                    let eased = MotionsmithEasing::EaseInCubic.evaluate(p_out);
                    scale_mult *= 1.0 - 0.18 * eased;
                    alpha_mult *= (1.0 - eased).clamp(0.0, 1.0);
                }
                _ => {
                    let eased = MotionsmithEasing::EaseInCubic.evaluate(p_out);
                    alpha_mult *= (1.0 - eased).clamp(0.0, 1.0);
                }
            }
        }
    }

    EvaluatedTimedTextMotion {
        visible_text,
        offset_x_norm,
        offset_y_norm,
        scale_mult: scale_mult.clamp(0.02, 8.0),
        rotation_deg,
        opacity: (text.opacity * alpha_mult).clamp(0.0, 1.0),
        requires_tier1_hyperframes: requires_tier1,
    }
}

fn evaluate_deterministic_shake(t_ms: f64, window_ms: f64, params: &Value) -> (f64, f64, f64) {
    if t_ms > window_ms || window_ms <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let intensity = params
        .get("intensity")
        .and_then(Value::as_f64)
        .unwrap_or(0.012)
        .clamp(0.0, 0.15);
    let freq = params
        .get("frequencyHz")
        .and_then(Value::as_f64)
        .unwrap_or(22.0)
        .clamp(1.0, 60.0);
    let seed = params.get("seed").and_then(Value::as_u64).unwrap_or(7);
    let phase_a = ((seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 16) & 0xFFFF) as f64 / 10_430.378;
    let phase_b = ((seed.wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 16) & 0xFFFF) as f64 / 10_430.378;
    let decay = (1.0 - (t_ms / window_ms).clamp(0.0, 1.0)).powi(2);
    let w = std::f64::consts::TAU * freq * (t_ms / 1000.0);
    let dx = intensity * decay * ((w + phase_a).sin() * 0.7 + (1.73 * w + phase_b).cos() * 0.3);
    let dy = intensity
        * 0.65
        * decay
        * ((1.31 * w + phase_b).sin() * 0.65 + (2.17 * w + phase_a).cos() * 0.35);
    let rot = (intensity * 95.0) * decay * (0.85 * w + phase_a).sin();
    (dx, dy, rot)
}

/// Straight-alpha RGBA8 rasterized `TimedText` card in reference-scaled coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct RasterizedTimedTextCard {
    pub width: u32,
    pub height: u32,
    pub margin_px: u32,
    pub logical_card_width: u32,
    pub logical_card_height: u32,
    pub reference_width: f64,
    pub reference_height: f64,
    pub straight_rgba: Vec<u8>,
    pub metrics: ShapedTextMetrics,
}

/// Full-canvas (`canvas_width × canvas_height`) straight-alpha RGBA8 overlay frame with evaluated motion.
#[derive(Clone, Debug, PartialEq)]
pub struct RasterizedTimedTextFrame {
    pub width: u32,
    pub height: u32,
    pub straight_rgba: Vec<u8>,
    pub motion: EvaluatedTimedTextMotion,
    pub metrics: ShapedTextMetrics,
}

/// Rasterizes a `TimedText` card (rounded background pill, soft drop shadow, crisp outer stroke,
/// and shaped `SIL OFL-1.1` + `Noto`/`COLR` glyphs) into a **straight-alpha** (`demultiply()`) RGBA8 buffer.
pub fn render_timed_text_card_rgba(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    text: &TimedText,
    canvas_width: u32,
    canvas_height: u32,
    visible_text_override: Option<&str>,
) -> Result<RasterizedTimedTextCard, String> {
    if canvas_width == 0 || canvas_height == 0 {
        return Err("Canvas dimensions must be positive.".into());
    }
    let inputs = title_raster_inputs(
        f64::from(canvas_width),
        f64::from(canvas_height),
        text.width.clamp(0.06, 1.0),
        text.style.size.clamp(16.0, 220.0),
    )
    .ok_or_else(|| "Invalid title_raster_inputs for TimedText.".to_owned())?;

    let resolved_fid = text.style.resolved_font_id();
    let family_name = canonical_font_family_name(&resolved_fid)
        .unwrap_or_else(|| text.style.resolved_font_family());
    let font_id = canonical_font_id(&resolved_fid).unwrap_or(resolved_fid);

    let base_size = (text.style.size.clamp(16.0, 220.0)) as f32;
    let pad = inputs.padding.ceil().max(2.0) as f32;
    let card_w = inputs.width.clamp(4, 4096);
    let inner_w = (card_w as f32 - 2.0 * pad).max(4.0);

    let raw_copy = match visible_text_override {
        Some(s) => s.to_owned(),
        None if text.style.uppercase => text.text.to_uppercase(),
        None => text.text.clone(),
    };
    let shaping_copy = if raw_copy.is_empty() {
        " ".to_owned()
    } else {
        raw_copy.clone()
    };

    let letter_spacing = text.style.letter_spacing.clamp(-4.0, 24.0) as f32;
    let has_rtl_chars = shaping_copy.chars().any(|c| {
        matches!(
            c as u32,
            0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
        )
    });
    let compute_wrap_w = |sz: f32| -> f32 {
        if letter_spacing > 0.0 && !has_rtl_chars {
            let approx_adv = (sz * 0.55).max(8.0);
            (inner_w / (1.0 + letter_spacing / approx_adv)).max(4.0)
        } else {
            inner_w
        }
    };
    let line_spacing_mult = text.style.line_spacing.clamp(0.8, 3.0) as f32;
    let align = match text.style.alignment {
        TextAlignment::Left => Align::Left,
        TextAlignment::Center => Align::Center,
        TextAlignment::Right => Align::Right,
    };
    let attrs = Attrs::new()
        .family(Family::Name(&family_name))
        .weight(Weight(text.style.weight.clamp(100, 900)))
        .style(if text.style.italic {
            Style::Italic
        } else {
            Style::Normal
        });

    let shape_at_size = |fs: &mut FontSystem, sz: f32, wrap_mode: Wrap| -> (Buffer, f32, f32) {
        let lh = (sz * line_spacing_mult).max(sz);
        let ww = compute_wrap_w(sz);
        let mut buf = Buffer::new(fs, Metrics::new(sz, lh));
        buf.set_wrap(fs, wrap_mode);
        buf.set_size(fs, Some(ww), None);
        buf.set_text(fs, &shaping_copy, attrs, Shaping::Advanced);
        for line in &mut buf.lines {
            line.set_align(Some(align));
        }
        buf.shape_until_scroll(fs, false);
        (buf, lh, ww)
    };

    // Shape with `Wrap::Word` first so single words never break mid-word across 2 lines;
    // if an unbroken word exceeds `wrap_inner_w`, auto-shrink the font size to fit cleanly.
    let (mut buffer, mut line_h, mut wrap_inner_w) =
        shape_at_size(font_system, base_size, Wrap::Word);
    let max_run_w = buffer
        .layout_runs()
        .map(|r| r.line_w)
        .fold(0.0_f32, f32::max);
    if max_run_w > wrap_inner_w * 1.01 && wrap_inner_w > 8.0 {
        let fitted_sz = (base_size * (wrap_inner_w / max_run_w) * 0.96).clamp(12.0, base_size);
        (buffer, line_h, wrap_inner_w) = shape_at_size(font_system, fitted_sz, Wrap::Word);
        let retry_max_w = buffer
            .layout_runs()
            .map(|r| r.line_w)
            .fold(0.0_f32, f32::max);
        if retry_max_w > wrap_inner_w * 1.05 {
            (buffer, line_h, wrap_inner_w) =
                shape_at_size(font_system, fitted_sz, Wrap::WordOrGlyph);
        }
    }

    let metrics =
        collect_buffer_metrics(&buffer, font_id, family_name, line_h, raw_copy.is_empty());

    let stroke_extra = text.style.stroke_width.clamp(0.0, 16.0).ceil() as u32;
    let shadow_margin = if text.style.shadow_opacity > 0.01 {
        let blur = text.style.shadow_blur.clamp(0.0, 40.0);
        let ox = text.style.shadow_offset_x.abs().min(32.0);
        let oy = text.style.shadow_offset_y.abs().min(32.0);
        (blur + ox.max(oy)).ceil() as u32 + 2
    } else {
        0
    };
    let margin = stroke_extra + shadow_margin;

    let card_h = ((metrics.height_px + 2.0 * pad + 1.0)
        .ceil()
        .min((inputs.reference_height as f32) * 2.0)
        .max(4.0)) as u32;
    let pix_w = (card_w + margin * 2).clamp(4, 4096);
    let pix_h = (card_h + margin * 2).clamp(4, 4096);

    let mut pixmap = Pixmap::new(pix_w, pix_h)
        .ok_or_else(|| format!("Failed to allocate {pix_w}x{pix_h} TimedText Pixmap."))?;

    let card_x0 = margin as f32;
    let card_y0 = margin as f32;

    // 1. Optional rounded background card + soft card shadow
    if text.style.background_opacity > 0.001 {
        let radius =
            (text.style.corner_radius as f32).clamp(0.0, (card_w.min(card_h) as f32) * 0.48);

        if text.style.shadow_opacity > 0.01 {
            let [sr, sg, sb] = unpack_rgb(text.style.shadow_rgb);
            let blur = (text.style.shadow_blur as f32).clamp(1.0, 32.0);
            let ox = (text.style.shadow_offset_x as f32).clamp(-32.0, 32.0);
            let oy = (text.style.shadow_offset_y as f32).clamp(-32.0, 32.0);
            let taps = 4usize;
            for step in (1..=taps).rev() {
                let spread = blur * (step as f32 / taps as f32) * 0.55;
                let tap_alpha =
                    (text.style.shadow_opacity as f32 / (taps as f32 + 0.6)).clamp(0.0, 1.0);
                if let Some(path) = build_rounded_rect_path(
                    card_x0 + ox - spread,
                    card_y0 + oy - spread,
                    card_w as f32 + spread * 2.0,
                    card_h as f32 + spread * 2.0,
                    radius + spread,
                ) {
                    let paint = Paint {
                        shader: tiny_skia::Shader::SolidColor(Color::from_rgba8(
                            sr,
                            sg,
                            sb,
                            (tap_alpha * 255.0).round() as u8,
                        )),
                        anti_alias: true,
                        ..Default::default()
                    };
                    pixmap.fill_path(
                        &path,
                        &paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            }
        }

        let [br, bg, bb] = unpack_rgb(text.style.background_rgb);
        let ba = (text.style.background_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if let Some(path) =
            build_rounded_rect_path(card_x0, card_y0, card_w as f32, card_h as f32, radius)
        {
            let paint = Paint {
                shader: tiny_skia::Shader::SolidColor(Color::from_rgba8(br, bg, bb, ba)),
                anti_alias: true,
                ..Default::default()
            };
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    // If typewriter frame currently has 0 revealed glyphs, return the card immediately.
    if raw_copy.is_empty() {
        return Ok(RasterizedTimedTextCard {
            width: pix_w,
            height: pix_h,
            margin_px: margin,
            logical_card_width: card_w,
            logical_card_height: card_h,
            reference_width: inputs.reference_width,
            reference_height: inputs.reference_height,
            straight_rgba: demultiply_pixmap(&pixmap),
            metrics,
        });
    }

    let origin_x = (card_x0 + pad).round() as i32;
    let origin_y = (card_y0 + pad).round() as i32;

    // 2. Optional glyph drop shadow (when background is transparent or text has explicit shadow)
    if text.style.shadow_opacity > 0.01 && text.style.background_opacity <= 0.25 {
        let [sr, sg, sb] = unpack_rgb(text.style.shadow_rgb);
        let sa = (text.style.shadow_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let ox = text.style.shadow_offset_x.clamp(-32.0, 32.0).round() as i32;
        let oy = text.style.shadow_offset_y.clamp(-32.0, 32.0).round() as i32;
        let blur_r = (text.style.shadow_blur.clamp(0.0, 16.0) * 0.25).round() as i32;
        if blur_r <= 0 {
            draw_glyph_pass(
                &mut pixmap,
                font_system,
                swash_cache,
                &buffer,
                origin_x + ox,
                origin_y + oy,
                inner_w,
                wrap_inner_w,
                letter_spacing,
                align,
                [sr, sg, sb, sa],
                0,
                true,
            );
        } else {
            let offsets = [(-blur_r, 0), (blur_r, 0), (0, -blur_r), (0, blur_r), (0, 0)];
            let tap_a = (u16::from(sa) / 3).min(255) as u8;
            for (dx, dy) in offsets {
                draw_glyph_pass(
                    &mut pixmap,
                    font_system,
                    swash_cache,
                    &buffer,
                    origin_x + ox + dx,
                    origin_y + oy + dy,
                    inner_w,
                    wrap_inner_w,
                    letter_spacing,
                    align,
                    [sr, sg, sb, tap_a],
                    0,
                    true,
                );
            }
        }
    }

    // 3. Optional crisp outer glyph stroke pass drawn behind glyph fill
    if let Some(stroke_rgb) = text.style.stroke_rgb
        && text.style.stroke_width > 0.1
    {
        let [kr, kg, kb] = unpack_rgb(stroke_rgb);
        let radius_px = text.style.stroke_width.clamp(0.5, 16.0).ceil() as i32;
        draw_glyph_pass(
            &mut pixmap,
            font_system,
            swash_cache,
            &buffer,
            origin_x,
            origin_y,
            inner_w,
            wrap_inner_w,
            letter_spacing,
            align,
            [kr, kg, kb, 255],
            radius_px,
            true,
        );
    }

    // 4. Primary foreground glyph fill (including `COLR` color emoji!)
    let [fr, fg, fb] = unpack_rgb(text.style.foreground_rgb);
    draw_glyph_pass(
        &mut pixmap,
        font_system,
        swash_cache,
        &buffer,
        origin_x,
        origin_y,
        inner_w,
        wrap_inner_w,
        letter_spacing,
        align,
        [fr, fg, fb, 255],
        0,
        false,
    );

    Ok(RasterizedTimedTextCard {
        width: pix_w,
        height: pix_h,
        margin_px: margin,
        logical_card_width: card_w,
        logical_card_height: card_h,
        reference_width: inputs.reference_width,
        reference_height: inputs.reference_height,
        straight_rgba: demultiply_pixmap(&pixmap),
        metrics,
    })
}

/// Evaluates `TimedText` motion at `elapsed_ms` and composites the animated card onto a full
/// `canvas_width × canvas_height` **straight-alpha** (`demultiply()`) RGBA8 overlay frame.
pub fn render_timed_text_frame_rgba(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    text: &TimedText,
    canvas_width: u32,
    canvas_height: u32,
    elapsed_ms: f64,
    total_duration_ms: f64,
) -> Result<RasterizedTimedTextFrame, String> {
    if canvas_width == 0 || canvas_height == 0 || canvas_width > 4096 || canvas_height > 4096 {
        return Err(format!(
            "Canvas dimensions {canvas_width}x{canvas_height} must be within 1..=4096."
        ));
    }
    let motion = evaluate_timed_text_motion(text, elapsed_ms, total_duration_ms);
    let card = render_timed_text_card_rgba(
        font_system,
        swash_cache,
        text,
        canvas_width,
        canvas_height,
        Some(&motion.visible_text),
    )?;

    let mut frame = Pixmap::new(canvas_width, canvas_height).ok_or_else(|| {
        format!("Failed to allocate {canvas_width}x{canvas_height} frame Pixmap.")
    })?;

    if motion.opacity <= 1e-4 {
        return Ok(RasterizedTimedTextFrame {
            width: canvas_width,
            height: canvas_height,
            straight_rgba: vec![0u8; (canvas_width as usize) * (canvas_height as usize) * 4],
            motion,
            metrics: card.metrics,
        });
    }

    // Reconstruct premultiplied Pixmap for the card so tiny-skia can bilinear-filter scale + rotation cleanly.
    let mut card_pixmap = Pixmap::new(card.width, card.height)
        .ok_or_else(|| "Failed to allocate card Pixmap.".to_owned())?;
    for (dst, &[r, g, b, a]) in card_pixmap
        .pixels_mut()
        .iter_mut()
        .zip(card.straight_rgba.as_chunks::<4>().0.iter())
    {
        if a > 0 {
            let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
            if let Some(pm) = PremultipliedColorU8::from_rgba(pr, pg, pb, a) {
                *dst = pm;
            }
        }
    }

    let ref_to_canvas_x = f64::from(canvas_width) / card.reference_width.max(1.0);
    let ref_to_canvas_y = f64::from(canvas_height) / card.reference_height.max(1.0);
    let base_scale = 0.5 * (ref_to_canvas_x + ref_to_canvas_y);

    let dst_x = (f64::from(canvas_width) * (text.x + motion.offset_x_norm)) as f32;
    let dst_y = (f64::from(canvas_height) * (text.y + motion.offset_y_norm)) as f32;
    let unscaled_w = (f64::from(card.logical_card_width) * base_scale) as f32;
    let unscaled_h = (f64::from(card.logical_card_height) * base_scale) as f32;
    let center_x = dst_x + 0.5 * unscaled_w;
    let center_y = dst_y + 0.5 * unscaled_h;

    let eff_scale = (base_scale * motion.scale_mult) as f32;
    let card_cx = 0.5 * (card.width as f32);
    let card_cy = 0.5 * (card.height as f32);

    let transform = Transform::from_translate(-card_cx, -card_cy)
        .post_scale(eff_scale, eff_scale)
        .post_rotate(motion.rotation_deg as f32)
        .post_translate(center_x, center_y);

    let paint = PixmapPaint {
        opacity: motion.opacity as f32,
        quality: FilterQuality::Bilinear,
        ..Default::default()
    };
    frame.draw_pixmap(0, 0, card_pixmap.as_ref(), &paint, transform, None);

    Ok(RasterizedTimedTextFrame {
        width: canvas_width,
        height: canvas_height,
        straight_rgba: demultiply_pixmap(&frame),
        motion,
        metrics: card.metrics,
    })
}

fn unpack_rgb(rgb: u32) -> [u8; 3] {
    [
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    ]
}

fn build_rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rad = r.clamp(0.0, 0.5 * w.min(h));
    let mut pb = PathBuilder::new();
    if rad <= 0.25 {
        pb.push_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    // Cubic-bezier circle approximation kappa = 0.55228475
    let k = 0.552_284_8 * rad;
    let x1 = x + w;
    let y1 = y + h;
    pb.move_to(x + rad, y);
    pb.line_to(x1 - rad, y);
    pb.cubic_to(x1 - rad + k, y, x1, y + rad - k, x1, y + rad);
    pb.line_to(x1, y1 - rad);
    pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    pb.line_to(x + rad, y1);
    pb.cubic_to(x + rad - k, y1, x, y1 - rad + k, x, y1 - rad);
    pb.line_to(x, y + rad);
    pb.cubic_to(x, y + rad - k, x + rad - k, y, x + rad, y);
    pb.close();
    pb.finish()
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph_pass(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    buffer: &Buffer,
    origin_x: i32,
    origin_y: i32,
    inner_w: f32,
    wrap_inner_w: f32,
    letter_spacing: f32,
    align: Align,
    tint_rgba: [u8; 4],
    stroke_radius: i32,
    monochrome_tint_only: bool,
) {
    let w_i = pixmap.width() as i32;
    let h_i = pixmap.height() as i32;
    let [fg_r, fg_g, fg_b, fg_a] = tint_rgba;

    let disk_offsets: Vec<(i32, i32)> = if stroke_radius <= 0 {
        vec![(0, 0)]
    } else {
        let r2 = stroke_radius * stroke_radius;
        let mut pts = Vec::new();
        for dy in -stroke_radius..=stroke_radius {
            for dx in -stroke_radius..=stroke_radius {
                if dx * dx + dy * dy <= r2 {
                    pts.push((dx, dy));
                }
            }
        }
        pts
    };

    // Compensate alignment base for narrowed `wrap_inner_w` relative to `inner_w`.
    let wrap_slack = (inner_w - wrap_inner_w).max(0.0);
    let base_align_dx = match align {
        Align::Left | Align::Justified | Align::End => 0.0,
        Align::Center => 0.5 * wrap_slack,
        Align::Right => wrap_slack,
    };

    for run in buffer.layout_runs() {
        let baseline_y = run.line_y;
        let glyph_len = run.glyphs.len();
        let is_rtl = run.rtl || run.glyphs.iter().any(|g| g.level.is_rtl());
        // Never apply post-shaping letter_spacing on cursive RTL runs (preserves Arabic ligatures),
        // and clamp positive tracking on LTR runs so `run.line_w + total_extra <= inner_w`.
        let (eff_spacing, total_extra) = if is_rtl || glyph_len <= 1 {
            (0.0, 0.0)
        } else if letter_spacing > 0.0 {
            let raw_extra = letter_spacing * ((glyph_len - 1) as f32);
            let max_extra = (inner_w - run.line_w).max(0.0);
            let clamped = raw_extra.min(max_extra);
            (clamped / ((glyph_len - 1) as f32), clamped)
        } else {
            let raw_extra = letter_spacing * ((glyph_len - 1) as f32);
            (letter_spacing, raw_extra)
        };
        let align_shift = base_align_dx
            + match align {
                Align::Left | Align::Justified | Align::End => 0.0,
                Align::Center => -0.5 * total_extra,
                Align::Right => -total_extra,
            };

        for (g_idx, glyph) in run.glyphs.iter().enumerate() {
            let kern_dx = align_shift + eff_spacing * (g_idx as f32);
            let phys = glyph.physical((kern_dx, 0.0), 1.0);
            let Some(img) = swash_cache.get_image(font_system, phys.cache_key) else {
                continue;
            };
            let gw = img.placement.width as i32;
            let gh = img.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            let base_x = origin_x + phys.x + img.placement.left;
            let base_y = origin_y + (baseline_y.round() as i32) + phys.y - img.placement.top;

            for &(odx, ody) in &disk_offsets {
                let gx0 = base_x + odx;
                let gy0 = base_y + ody;
                match img.content {
                    SwashContent::Mask => {
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let cov = img.data[(row * gw + col) as usize];
                                if cov == 0 {
                                    continue;
                                }
                                let a = ((u16::from(cov) * u16::from(fg_a) + 127) / 255) as u8;
                                blend_premultiplied_over(
                                    pixmap.pixels_mut(),
                                    (py * w_i + px) as usize,
                                    fg_r,
                                    fg_g,
                                    fg_b,
                                    a,
                                );
                            }
                        }
                    }
                    SwashContent::Color => {
                        let rgba_chunks = img.data.as_chunks::<4>().0;
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let idx = (row * gw + col) as usize;
                                if let Some(&[cr, cg, cb, ca]) = rgba_chunks.get(idx) {
                                    if ca == 0 {
                                        continue;
                                    }
                                    let a = ((u16::from(ca) * u16::from(fg_a) + 127) / 255) as u8;
                                    let (rr, rg, rb) = if monochrome_tint_only {
                                        (fg_r, fg_g, fg_b)
                                    } else {
                                        (cr, cg, cb)
                                    };
                                    blend_premultiplied_over(
                                        pixmap.pixels_mut(),
                                        (py * w_i + px) as usize,
                                        rr,
                                        rg,
                                        rb,
                                        a,
                                    );
                                }
                            }
                        }
                    }
                    SwashContent::SubpixelMask => {
                        let sub_chunks = img.data.as_chunks::<4>().0;
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let idx = (row * gw + col) as usize;
                                if let Some(&[sr, sg, sb, _]) = sub_chunks.get(idx) {
                                    let cov =
                                        ((u16::from(sr) + u16::from(sg) + u16::from(sb)) / 3) as u8;
                                    if cov == 0 {
                                        continue;
                                    }
                                    let a = ((u16::from(cov) * u16::from(fg_a) + 127) / 255) as u8;
                                    blend_premultiplied_over(
                                        pixmap.pixels_mut(),
                                        (py * w_i + px) as usize,
                                        fg_r,
                                        fg_g,
                                        fg_b,
                                        a,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_buffer_metrics(
    buffer: &Buffer,
    font_id: String,
    family: String,
    line_h: f32,
    intentionally_empty: bool,
) -> ShapedTextMetrics {
    if intentionally_empty {
        return ShapedTextMetrics {
            font_id,
            family,
            width_px: 1.0,
            height_px: line_h.ceil().max(1.0),
            line_count: 0,
            glyph_count: 0,
            missing_glyph_count: 0,
            has_rtl_run: false,
            fallback_warning: None,
        };
    }

    let mut max_w = 0.0f32;
    let mut max_y = 0.0f32;
    let mut line_count = 0usize;
    let mut glyph_count = 0usize;
    let mut missing_glyph_count = 0usize;
    let mut has_rtl_run = false;
    let mut covered_by_line: BTreeMap<usize, (&str, Vec<bool>)> = BTreeMap::new();

    for run in buffer.layout_runs() {
        line_count += 1;
        max_w = max_w.max(run.line_w);
        max_y = max_y.max(run.line_top + run.line_height.max(line_h));
        if run.rtl {
            has_rtl_run = true;
        }
        let entry = covered_by_line
            .entry(run.line_i)
            .or_insert_with(|| (run.text, vec![false; run.text.len()]));
        let line_len = entry.0.len();
        for g in run.glyphs {
            glyph_count += 1;
            if g.level.is_rtl() {
                has_rtl_run = true;
            }
            let start = g.start.min(line_len);
            let end = g.end.min(line_len);
            for flag in &mut entry.1[start..end] {
                *flag = true;
            }
            if g.glyph_id == 0 {
                missing_glyph_count += 1;
            }
        }
    }

    for (_, (line_text, covered)) in covered_by_line {
        for (byte_idx, ch) in line_text.char_indices() {
            if !covered[byte_idx]
                && !ch.is_whitespace()
                && !ch.is_control()
                && !matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}')
            {
                missing_glyph_count += 1;
            }
        }
    }

    let fallback_warning = (missing_glyph_count > 0).then(|| {
        format!(
            "Detected {missing_glyph_count} missing `.notdef` glyph(s) while shaping TimedText with `{family}`."
        )
    });

    ShapedTextMetrics {
        font_id,
        family,
        width_px: max_w.ceil().max(1.0),
        height_px: max_y.ceil().max(line_h.ceil().max(1.0)),
        line_count,
        glyph_count,
        missing_glyph_count,
        has_rtl_run,
        fallback_warning,
    }
}

fn demultiply_pixmap(pixmap: &Pixmap) -> Vec<u8> {
    let pixels = pixmap.pixels();
    let mut straight_rgba = Vec::with_capacity(pixels.len() * 4);
    for px in pixels {
        let c = px.demultiply();
        straight_rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    straight_rgba
}

#[inline]
fn blend_premultiplied_over(
    dst_pixels: &mut [PremultipliedColorU8],
    idx: usize,
    src_r: u8,
    src_g: u8,
    src_b: u8,
    src_a: u8,
) {
    if src_a == 0 {
        return;
    }
    let pr = ((u16::from(src_r) * u16::from(src_a) + 127) / 255) as u8;
    let pg = ((u16::from(src_g) * u16::from(src_a) + 127) / 255) as u8;
    let pb = ((u16::from(src_b) * u16::from(src_a) + 127) / 255) as u8;

    let dst = dst_pixels[idx];
    if dst.alpha() == 0 || src_a == 255 {
        if let Some(pm) = PremultipliedColorU8::from_rgba(pr, pg, pb, src_a) {
            dst_pixels[idx] = pm;
        }
        return;
    }

    let inv_sa = 255u16 - u16::from(src_a);
    let out_a = (u16::from(src_a) + (u16::from(dst.alpha()) * inv_sa + 127) / 255).min(255) as u8;
    let out_r =
        (u16::from(pr) + (u16::from(dst.red()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    let out_g =
        (u16::from(pg) + (u16::from(dst.green()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    let out_b =
        (u16::from(pb) + (u16::from(dst.blue()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    if let Some(pm) = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a) {
        dst_pixels[idx] = pm;
    }
}
