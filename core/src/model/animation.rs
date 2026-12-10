//! Editable display list. A provider can describe geometry and motion, never executable content.
use super::{ModelError, SourceId, source::Source};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipScope {
    pub source: SourceId,
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipAnimation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub scope: ClipScope,
    pub scene: Scene,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<ReferenceFrame>,
    /// PNG flattened by the local image picker. The AI sees only the presence of a local image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Composite this MotionScene behind the segmented foreground speaker (`VNGeneratePersonSegmentationRequest`).
    #[serde(default, alias = "behindSubject", skip_serializing_if = "is_false")]
    pub behind_subject: bool,
    /// Optional named internal event timestamps in animation-local milliseconds (`0..=300_000`,
    /// e.g. `{"bar_land": 2000}`) for flick-accurate `AudioClipAnchor::VisualElement` sync (`CRE-06`).
    #[serde(
        default,
        alias = "eventsMs",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub events_ms: BTreeMap<String, u32>,
}

/// The local framing used to generate footage-relative graphics. Never sent to the model.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceFrame {
    pub width: u32,
    pub height: u32,
    pub fill: bool,
    pub x: f64,
    pub y: f64,
    pub rotation: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub title: String,
    /// Back to front. Positions use the upright, framed video canvas, with the origin at top left.
    pub layers: Vec<Layer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Primitive {
    Rectangle,
    Pill,
    Ellipse,
    Polygon,
    Line,
    Text,
    Image,
    Icon,
    Asset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MotionFontFamily {
    #[default]
    #[serde(alias = "sans")]
    Sans,
    #[serde(alias = "serif")]
    Serif,
    #[serde(alias = "mono")]
    Mono,
}

impl MotionFontFamily {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Sans)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MotionTextAlignment {
    #[default]
    #[serde(alias = "center")]
    Center,
    #[serde(alias = "left")]
    Left,
    #[serde(alias = "right")]
    Right,
}

impl MotionTextAlignment {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Center)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionRevealMode {
    #[default]
    None,
    Fade,
    WipeRight,
    SlideUpMask,
    Typewriter,
    WordPop,
}

impl MotionRevealMode {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::None)
    }
}

pub const BUILTIN_MOTION_ICONS: &[&str] = &[
    "ugli_mark",
    "arrow_right",
    "sparkle",
    "check",
    "command_key",
];

fn is_zero_f32(v: &f32) -> bool {
    *v == 0.0
}

fn default_font_weight() -> u16 {
    700
}

fn is_default_font_weight(w: &u16) -> bool {
    *w == 700
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub name: String,
    pub kind: Primitive,
    #[serde(default)]
    pub text: String,
    pub color: String,
    pub width: f64,
    pub height: f64,
    /// Seconds relative to the selected source interval. End is exclusive.
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub points: Vec<Point>,
    pub keys: Vec<Keyframe>,
    // --- MotionScene v2 shape & container primitives (backward-compatible #[serde(default)]) ---
    #[serde(default, alias = "cornerRadius", skip_serializing_if = "is_zero_f32")]
    pub corner_radius: f32,
    #[serde(default, alias = "shadowOpacity", skip_serializing_if = "is_zero_f32")]
    pub shadow_opacity: f32,
    #[serde(default, alias = "shadowBlur", skip_serializing_if = "is_zero_f32")]
    pub shadow_blur: f32,
    #[serde(
        default,
        alias = "borderColor",
        skip_serializing_if = "Option::is_none"
    )]
    pub border_color: Option<String>,
    #[serde(default, alias = "borderWidth", skip_serializing_if = "is_zero_f32")]
    pub border_width: f32,
    #[serde(default, alias = "backdropBlur", skip_serializing_if = "is_zero_f32")]
    pub backdrop_blur: f32,
    #[serde(
        default,
        alias = "gradientEndColor",
        skip_serializing_if = "Option::is_none"
    )]
    pub gradient_end_color: Option<String>,
    // --- MotionScene v2 typography primitives ---
    #[serde(
        default,
        alias = "fontFamily",
        skip_serializing_if = "MotionFontFamily::is_default"
    )]
    pub font_family: MotionFontFamily,
    #[serde(
        default = "default_font_weight",
        alias = "fontWeight",
        skip_serializing_if = "is_default_font_weight"
    )]
    pub font_weight: u16,
    #[serde(default, alias = "letterSpacing", skip_serializing_if = "is_zero_f32")]
    pub letter_spacing: f32,
    #[serde(default, skip_serializing_if = "MotionTextAlignment::is_default")]
    pub alignment: MotionTextAlignment,
    #[serde(default, skip_serializing_if = "is_false")]
    pub uppercase: bool,
    #[serde(
        default,
        alias = "strokeColor",
        skip_serializing_if = "Option::is_none"
    )]
    pub stroke_color: Option<String>,
    #[serde(default, alias = "strokeWidth", skip_serializing_if = "is_zero_f32")]
    pub stroke_width: f32,
    // --- MotionScene v2 reveal & icon/asset primitives ---
    #[serde(default, skip_serializing_if = "MotionRevealMode::is_default")]
    pub reveal: MotionRevealMode,
    #[serde(default, alias = "iconName", skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, alias = "assetPath", skip_serializing_if = "Option::is_none")]
    pub asset_path: Option<String>,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: Primitive::Rectangle,
            text: String::new(),
            color: "#FFFFFF".into(),
            width: 0.2,
            height: 0.1,
            start: 0.0,
            end: 1.0,
            points: vec![],
            keys: vec![],
            corner_radius: 0.0,
            shadow_opacity: 0.0,
            shadow_blur: 0.0,
            border_color: None,
            border_width: 0.0,
            backdrop_blur: 0.0,
            gradient_end_color: None,
            font_family: MotionFontFamily::Sans,
            font_weight: 700,
            letter_spacing: 0.0,
            alignment: MotionTextAlignment::Center,
            uppercase: false,
            stroke_color: None,
            stroke_width: 0.0,
            reveal: MotionRevealMode::None,
            icon_name: None,
            asset_path: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EasingCurve {
    #[default]
    Linear,
    EaseInOut,
    CubicBezier {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Spring {
        /// Spring stiffness (`20.0..=600.0`, default `220.0`).
        stiffness: f64,
        /// Damping coefficient (`4.0..=60.0`, default `18.0`).
        damping: f64,
    },
}

impl EasingCurve {
    pub fn is_linear(&self) -> bool {
        matches!(self, Self::Linear)
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        match *self {
            Self::Linear | Self::EaseInOut => Ok(()),
            Self::CubicBezier { x1, y1, x2, y2 } => check(
                (0.0..=1.0).contains(&x1)
                    && (0.0..=1.0).contains(&x2)
                    && (-2.0..=3.0).contains(&y1)
                    && (-2.0..=3.0).contains(&y2),
                "invalid cubic bezier control points",
            ),
            Self::Spring { stiffness, damping } => check(
                (20.0..=600.0).contains(&stiffness) && (4.0..=60.0).contains(&damping),
                "invalid spring easing parameters",
            ),
        }
    }

    /// Evaluate the easing curve for normalized progress `t in [0, 1]`.
    pub fn evaluate(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        if t == 0.0 || t == 1.0 {
            return t;
        }
        match *self {
            Self::Linear => t,
            Self::EaseInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
            Self::CubicBezier { x1, y1, x2, y2 } => eval_cubic_bezier(t, x1, y1, x2, y2),
            Self::Spring { stiffness, damping } => {
                let omega = stiffness.sqrt();
                let zeta = damping / (2.0 * omega);
                // Map normalized [0, 1] onto ~0.85s physical settling window
                let tau = t * 0.85;
                let raw = if zeta < 1.0 {
                    let wd = omega * (1.0 - zeta * zeta).sqrt();
                    1.0 - (-zeta * omega * tau).exp()
                        * ((wd * tau).cos() + (zeta * omega / wd) * (wd * tau).sin())
                } else {
                    1.0 - (-omega * tau).exp() * (1.0 + omega * tau)
                };
                raw.clamp(-0.25, 1.25)
            }
        }
    }
}

fn eval_cubic_bezier(x: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let sample = |u: f64, p1: f64, p2: f64| {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
    };
    let slope = |u: f64, p1: f64, p2: f64| {
        let inv = 1.0 - u;
        3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
    };
    let mut u = x;
    for _ in 0..6 {
        let err = sample(u, x1, x2) - x;
        if err.abs() < 1e-6 {
            break;
        }
        let d = slope(u, x1, x2);
        if d.abs() < 1e-6 {
            break;
        }
        u = (u - err / d).clamp(0.0, 1.0);
    }
    sample(u, y1, y2)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct Keyframe {
    /// Fraction of the layer lifetime. Interpolate with `easing`, holding the first and last poses.
    pub at: f64,
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub rotation: f64,
    pub opacity: f64,
    #[serde(default, skip_serializing_if = "EasingCurve::is_linear")]
    pub easing: EasingCurve,
}

fn check(ok: bool, why: &'static str) -> Result<(), ModelError> {
    ok.then_some(()).ok_or(ModelError::Invalid(why))
}

fn is_valid_hex_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

impl Scene {
    pub fn validate(&self, duration: f64, has_image: bool) -> Result<(), ModelError> {
        check(
            duration.is_finite() && duration > 0.0,
            "invalid clip duration",
        )?;
        check(
            !self.title.trim().is_empty() && self.title.len() <= 160,
            "invalid animation title",
        )?;
        check(
            (1..=64).contains(&self.layers.len()),
            "animation must contain 1–64 layers",
        )?;
        for l in &self.layers {
            check(
                !l.name.trim().is_empty() && l.name.len() <= 120 && l.text.len() <= 512,
                "invalid layer label",
            )?;
            check(is_valid_hex_color(&l.color), "invalid layer color")?;
            if let Some(ref c) = l.border_color {
                check(is_valid_hex_color(c), "invalid layer border_color")?;
            }
            if let Some(ref c) = l.gradient_end_color {
                check(is_valid_hex_color(c), "invalid layer gradient_end_color")?;
            }
            if let Some(ref c) = l.stroke_color {
                check(is_valid_hex_color(c), "invalid layer stroke_color")?;
            }
            check(
                l.corner_radius.is_finite() && (0.0..=100.0).contains(&l.corner_radius),
                "invalid corner_radius",
            )?;
            check(
                l.shadow_opacity.is_finite() && (0.0..=1.0).contains(&l.shadow_opacity),
                "invalid shadow_opacity",
            )?;
            check(
                l.shadow_blur.is_finite() && (0.0..=80.0).contains(&l.shadow_blur),
                "invalid shadow_blur",
            )?;
            check(
                l.border_width.is_finite() && (0.0..=32.0).contains(&l.border_width),
                "invalid border_width",
            )?;
            check(
                l.backdrop_blur.is_finite() && (0.0..=64.0).contains(&l.backdrop_blur),
                "invalid backdrop_blur",
            )?;
            check(
                (400..=900).contains(&l.font_weight),
                "invalid font_weight (400..=900)",
            )?;
            check(
                l.letter_spacing.is_finite() && (-20.0..=40.0).contains(&l.letter_spacing),
                "invalid letter_spacing",
            )?;
            check(
                l.stroke_width.is_finite() && (0.0..=16.0).contains(&l.stroke_width),
                "invalid stroke_width",
            )?;
            check(
                l.start >= 0.0 && l.start < l.end && l.end <= duration + 1e-7,
                "layer exceeds selected clip",
            )?;
            check(
                l.width > 0.0 && l.width <= 2.0 && l.height > 0.0 && l.height <= 2.0,
                "invalid layer dimensions",
            )?;
            check(
                l.points.len() <= 128
                    && l.points
                        .iter()
                        .all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)),
                "invalid path points",
            )?;
            check(
                match l.kind {
                    Primitive::Polygon => l.points.len() >= 3,
                    Primitive::Line => l.points.len() >= 2,
                    Primitive::Text => !l.text.trim().is_empty(),
                    Primitive::Image => has_image,
                    Primitive::Icon => {
                        let icon = l
                            .icon_name
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(l.text.trim());
                        BUILTIN_MOTION_ICONS.contains(&icon)
                            || crate::render::find_lucide_icon(icon).is_some()
                    }
                    Primitive::Asset => l
                        .asset_path
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty() && p.len() <= 1024),
                    Primitive::Rectangle | Primitive::Pill | Primitive::Ellipse => true,
                },
                "layer is missing geometry, text, icon, asset or image",
            )?;
            check(
                (1..=64).contains(&l.keys.len()) && l.keys.windows(2).all(|k| k[0].at < k[1].at),
                "keyframes must be ordered",
            )?;
            for k in &l.keys {
                check(
                    (0.0..=1.0).contains(&k.at)
                        && (-2.0..=3.0).contains(&k.x)
                        && (-2.0..=3.0).contains(&k.y)
                        && (0.0..=8.0).contains(&k.scale)
                        && (-7200.0..=7200.0).contains(&k.rotation)
                        && (0.0..=1.0).contains(&k.opacity),
                    "invalid keyframe",
                )?;
            }
        }
        Ok(())
    }
}

pub fn validate_project(
    animations: &[ClipAnimation],
    sources: &[Source],
) -> Result<(), ModelError> {
    let mut scopes = BTreeSet::new();
    check(animations.len() <= 1024, "too many animations")?;
    for animation in animations {
        let scope = animation.scope;
        check(
            scopes.insert(scope)
                && scope.start >= 0
                && scope.end > scope.start
                && sources
                    .iter()
                    .any(|s| s.id == scope.source && scope.end <= s.duration.0),
            "unknown animation clip",
        )?;
        if let Some(view) = animation.reference {
            check(
                (1..=65536).contains(&view.width)
                    && (1..=65536).contains(&view.height)
                    && (-1.0..=1.0).contains(&view.x)
                    && (-1.0..=1.0).contains(&view.y)
                    && matches!(view.rotation, 0 | 90 | 180 | 270),
                "invalid reference canvas",
            )?;
        }
        animation.scene.validate(
            crate::time::Time(scope.end - scope.start).as_seconds_f64(),
            animation.image.is_some(),
        )?;
        check(animation.events_ms.len() <= 32, "too many animation events")?;
        for (ev_key, ev_ms) in &animation.events_ms {
            check(
                !ev_key.trim().is_empty()
                    && ev_key.len() <= 64
                    && !ev_key.chars().any(char::is_control)
                    && *ev_ms <= 300_000,
                "invalid animation event timestamp",
            )?;
        }
        if let Some(data) = &animation.image {
            check(data.len() <= 2_800_000, "local image too large")?;
            let png = STANDARD
                .decode(data)
                .map_err(|_| ModelError::Invalid("invalid local image"))?;
            check(
                png.len() >= 33
                    && png.starts_with(b"\x89PNG\r\n\x1a\n")
                    && &png[12..16] == b"IHDR"
                    && [16, 20].iter().all(|&i| {
                        (1..=1024).contains(&u32::from_be_bytes(png[i..i + 4].try_into().unwrap()))
                    }),
                "invalid local image size",
            )?;
        }
    }
    Ok(())
}

impl ClipScope {
    pub fn overlaps(self, other: Self) -> bool {
        self.source == other.source && self.start < other.end && other.start < self.end
    }
}

impl ClipAnimation {
    /// Stable identifier for surgical patching and live Studio selection.
    /// Falls back deterministically to the clip scope for legacy projects without a stored `id`.
    pub fn stable_id(&self) -> String {
        self.id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "anim-{}-{}-{}",
                    self.scope.source.as_uuid(),
                    self.scope.start,
                    self.scope.end
                )
            })
    }

    /// Assign a persistent UUID-based id if none is present yet and return it.
    pub fn ensure_id(&mut self) -> String {
        if let Some(existing) = self.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return existing.to_string();
        }
        let generated = format!("anim-{}", uuid::Uuid::now_v7());
        self.id = Some(generated.clone());
        generated
    }

    /// Human-readable label (explicit `label`, falling back to `scene.title`).
    pub fn display_label(&self) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.scene.title.clone())
    }

    /// Re-express surviving layers in the new clip's timebase. Positions at a cut through
    /// a moving keyframe are interpolated so the motion does not restart after an edit.
    pub fn fragment(&self, scope: ClipScope) -> Option<Self> {
        if !self.scope.overlaps(scope) || scope.end <= scope.start {
            return None;
        }
        if self.scope == scope {
            return Some(self.clone());
        }
        let ticks = crate::time::FLICKS_PER_SECOND as f64;
        let origin = (scope.start - self.scope.start) as f64 / ticks;
        let duration = (scope.end - scope.start) as f64 / ticks;
        let mut part = self.clone();
        part.scope = scope;
        if !self.events_ms.is_empty() {
            let origin_ms = (origin * 1000.0).round();
            let dur_ms = (duration * 1000.0).round().max(0.0);
            part.events_ms = self
                .events_ms
                .iter()
                .filter_map(|(k, &ms)| {
                    let shifted = (f64::from(ms) - origin_ms).round();
                    (shifted >= 0.0 && shifted <= dur_ms).then_some((k.clone(), shifted as u32))
                })
                .collect();
        }
        part.scene.layers = self
            .scene
            .layers
            .iter()
            .filter_map(|layer| {
                let lo = layer.start.max(origin);
                let hi = layer.end.min(origin + duration);
                if hi <= lo {
                    return None;
                }
                let lifetime = layer.end - layer.start;
                let a = (lo - layer.start) / lifetime;
                let b = (hi - layer.start) / lifetime;
                let mut keys = Vec::new();
                for pair in layer.keys.windows(2) {
                    if pair[0].at < a && a < pair[1].at {
                        keys.push(pair[0].interpolate(&pair[1], a));
                    }
                }
                keys.extend(
                    layer
                        .keys
                        .iter()
                        .filter(|k| a <= k.at && k.at <= b)
                        .cloned(),
                );
                for pair in layer.keys.windows(2) {
                    if pair[0].at < b && b < pair[1].at {
                        keys.push(pair[0].interpolate(&pair[1], b));
                    }
                }
                if keys.is_empty() {
                    let mut held = *if b < layer.keys.first()?.at {
                        layer.keys.first()?
                    } else {
                        layer.keys.last()?
                    };
                    held.at = a;
                    keys.push(held);
                }
                for key in &mut keys {
                    key.at = ((key.at - a) / (b - a)).clamp(0., 1.);
                }
                let mut clipped = layer.clone();
                clipped.keys = keys;
                clipped.start = (lo - origin).max(0.);
                clipped.end = (hi - origin).min(duration);
                Some(clipped)
            })
            .collect();
        if !part.scene.layers.iter().any(|l| l.kind == Primitive::Image) {
            part.image = None;
        }
        (!part.scene.layers.is_empty()).then_some(part)
    }
}

impl Keyframe {
    pub fn interpolate(&self, next: &Self, at: f64) -> Self {
        let raw_t = (at - self.at) / (next.at - self.at);
        let t = self.easing.evaluate(raw_t);
        let mix = |a: f64, b: f64| a + (b - a) * t;
        Self {
            at,
            x: mix(self.x, next.x),
            y: mix(self.y, next.y),
            scale: mix(self.scale, next.scale),
            rotation: mix(self.rotation, next.rotation),
            opacity: mix(self.opacity, next.opacity).clamp(0.0, 1.0),
            easing: self.easing,
        }
    }
}

/// Evaluate the same pose used when a scene is split or trimmed in the document.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn sample_motion_pose(first: Keyframe, next: Keyframe, at: f64) -> Keyframe {
    if next.at <= first.at {
        return first;
    }
    first.interpolate(&next, at)
}

/// Built-in reusable animated motion graphic templates (PRO-07 + Phase 2 Batch 9 viral presets).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationTemplateId {
    LowerThird,
    StepBadge,
    ChapterCard,
    HookTitleCard,
    BigStatCounter,
    VsComparisonCard,
    PromptCommandBar,
    SocialCtaEndcard,
}

impl AnimationTemplateId {
    pub const ALL: [Self; 8] = [
        Self::LowerThird,
        Self::StepBadge,
        Self::ChapterCard,
        Self::HookTitleCard,
        Self::BigStatCounter,
        Self::VsComparisonCard,
        Self::PromptCommandBar,
        Self::SocialCtaEndcard,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::LowerThird => "Lower Third Name Tag",
            Self::StepBadge => "Step Callout Badge",
            Self::ChapterCard => "Chapter Title Card",
            Self::HookTitleCard => "Hook Title Card",
            Self::BigStatCounter => "Big Stat Counter",
            Self::VsComparisonCard => "VS Comparison Card",
            Self::PromptCommandBar => "Prompt Command Bar",
            Self::SocialCtaEndcard => "Social CTA Endcard",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::LowerThird => "Clean speaker name & title pill with spring slide-in.",
            Self::StepBadge => "Punchy Pulp-accented numbered step pill for product demos.",
            Self::ChapterCard => {
                "Bold full-width chapter divider with smooth cubic-bezier entrance."
            }
            Self::HookTitleCard => {
                "Bold frame-0 scroll-stopper headline + Pulp eyebrow pill with spring pop-in."
            }
            Self::BigStatCounter => {
                "Animated ease-out counting metric (from -> to + suffix) with caption subline."
            }
            Self::VsComparisonCard => {
                "Sleek 2-card animated contrast card (red/muted vs Rind/Pulp highlight)."
            }
            Self::PromptCommandBar => {
                "Glass macOS command bar (⌘K icon + typewriter prompt text + pulsing Pulp cursor)."
            }
            Self::SocialCtaEndcard => {
                "Bold Pulp CTA pill + handle/URL subline + animated arrow_right icon."
            }
        }
    }
}

/// Optional rich parameters for Batch 9 viral motion presets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationTemplateParams<'a> {
    pub subtitle: Option<&'a str>,
    pub accent_hex: Option<&'a str>,
    pub eyebrow: Option<&'a str>,
    pub stat_from: Option<f64>,
    pub stat_to: Option<f64>,
    pub stat_suffix: Option<&'a str>,
    pub caption: Option<&'a str>,
    pub left_label: Option<&'a str>,
    pub left_text: Option<&'a str>,
    pub right_label: Option<&'a str>,
    pub right_text: Option<&'a str>,
    pub handle: Option<&'a str>,
    /// Optional vertical center suggested by `get_subject_framing` open `freeZones` when `placement == Auto`.
    pub preferred_free_y: Option<f64>,
}

/// Optional explicit placement override for `apply_animation_template`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationPlacement {
    #[default]
    Auto,
    Top,
    Center,
    Bottom,
}

/// Canvas and caption layout context used to generate safe, aspect-aware motion graphics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnimationLayoutContext {
    pub is_vertical_9x16: bool,
    pub captions_enabled: bool,
    pub captions_at_bottom: bool,
    pub placement: AnimationPlacement,
}

/// Generate a validated display-list `Scene` from a built-in motion template (defaults to 16:9).
pub fn build_animation_template(
    template: AnimationTemplateId,
    title: &str,
    subtitle: Option<&str>,
    duration_sec: f64,
    accent_hex: Option<&str>,
) -> Scene {
    build_animation_template_for_context(
        template,
        title,
        subtitle,
        duration_sec,
        accent_hex,
        AnimationLayoutContext::default(),
    )
}

/// Generate a validated, canvas- and caption-aware v2 `Scene` from a built-in motion template.
///
/// Enforces horizontal safe margins (`[0.08, 0.92]` on `Vertical9x16`, `[0.05, 0.95]` on
/// `Landscape16x9`), uses Ugli v3.0 tokens (Obsidian `#141416`, Pulp `#FF5500`, Pith `#FBE8C2`),
/// and automatically avoids bottom captions when `placement == Auto`.
pub fn build_animation_template_for_context(
    template: AnimationTemplateId,
    title: &str,
    subtitle: Option<&str>,
    duration_sec: f64,
    accent_hex: Option<&str>,
    ctx: AnimationLayoutContext,
) -> Scene {
    build_animation_template_with_params(
        template,
        title,
        duration_sec,
        ctx,
        AnimationTemplateParams {
            subtitle,
            accent_hex,
            ..AnimationTemplateParams::default()
        },
    )
}

/// Generate a validated, aspect-aware & framing-aware v2 `Scene` from any built-in or viral preset.
pub fn build_animation_template_with_params(
    template: AnimationTemplateId,
    title: &str,
    duration_sec: f64,
    ctx: AnimationLayoutContext,
    params: AnimationTemplateParams<'_>,
) -> Scene {
    let dur = duration_sec.clamp(0.5, 30.0);
    let accent = params
        .accent_hex
        .filter(|c| is_valid_hex_color(c))
        .unwrap_or("#FF5500");
    let sub = params.subtitle.or(params.caption).unwrap_or("").trim();
    let spring = EasingCurve::Spring {
        stiffness: 240.0,
        damping: 18.0,
    };
    let smooth = EasingCurve::CubicBezier {
        x1: 0.22,
        y1: 1.0,
        x2: 0.36,
        y2: 1.0,
    };

    match template {
        AnimationTemplateId::LowerThird => {
            let (card_x, card_w, card_h, base_y, accent_x, text_x, text_w, text_align) =
                if ctx.is_vertical_9x16 {
                    let y = match ctx.placement {
                        AnimationPlacement::Top => 0.13,
                        AnimationPlacement::Center => 0.50,
                        AnimationPlacement::Bottom => 0.78,
                        AnimationPlacement::Auto => {
                            if ctx.captions_enabled && ctx.captions_at_bottom {
                                0.13
                            } else {
                                0.78
                            }
                        }
                    };
                    // Centered pill: [0.50 - 0.39, 0.50 + 0.39] = [0.11, 0.89] within [0.08, 0.92]
                    (
                        0.50,
                        0.78,
                        if sub.is_empty() { 0.085 } else { 0.115 },
                        y,
                        0.135,
                        0.52,
                        0.68,
                        MotionTextAlignment::Center,
                    )
                } else {
                    let y = match ctx.placement {
                        AnimationPlacement::Top => 0.14,
                        AnimationPlacement::Center => 0.50,
                        AnimationPlacement::Bottom => 0.84,
                        AnimationPlacement::Auto => {
                            if ctx.captions_enabled && ctx.captions_at_bottom {
                                0.14
                            } else {
                                0.84
                            }
                        }
                    };
                    // Left-aligned pill: [0.28 - 0.21, 0.28 + 0.21] = [0.07, 0.49] within [0.05, 0.95]
                    (
                        0.28,
                        0.42,
                        if sub.is_empty() { 0.10 } else { 0.13 },
                        y,
                        0.088,
                        0.295,
                        0.36,
                        MotionTextAlignment::Left,
                    )
                };

            let title_y = if sub.is_empty() {
                base_y
            } else {
                base_y - card_h * 0.17
            };
            let sub_y = base_y + card_h * 0.22;

            let mut layers = vec![
                Layer {
                    name: "Card Backdrop".into(),
                    kind: Primitive::Pill,
                    color: "#141416".into(),
                    width: card_w,
                    height: card_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 16.0,
                    shadow_opacity: 0.38,
                    shadow_blur: 18.0,
                    border_color: Some("#2C2C34".into()),
                    border_width: 1.5,
                    backdrop_blur: 10.0,
                    gradient_end_color: Some("#1E1D24".into()),
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: card_x,
                            y: base_y + 0.02,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.16,
                            x: card_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.86,
                            x: card_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: card_x,
                            y: base_y - 0.015,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Accent Bar".into(),
                    kind: Primitive::Rectangle,
                    color: accent.into(),
                    width: if ctx.is_vertical_9x16 { 0.018 } else { 0.012 },
                    height: card_h * 0.66,
                    start: 0.0,
                    end: dur,
                    corner_radius: 4.0,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: accent_x,
                            y: base_y,
                            scale: 0.3,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.18,
                            x: accent_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.86,
                            x: accent_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: accent_x,
                            y: base_y,
                            scale: 0.8,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Speaker Name".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FBE8C2".into(),
                    width: text_w,
                    height: if ctx.is_vertical_9x16 { 0.042 } else { 0.052 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    alignment: text_align,
                    shadow_opacity: 0.28,
                    reveal: MotionRevealMode::SlideUpMask,
                    keys: vec![
                        Keyframe {
                            at: 0.04,
                            x: text_x,
                            y: title_y,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.20,
                            x: text_x,
                            y: title_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.86,
                            x: text_x,
                            y: title_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: text_x,
                            y: title_y,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            if !sub.is_empty() {
                layers.push(Layer {
                    name: "Subtitle".into(),
                    kind: Primitive::Text,
                    text: sub.to_string(),
                    color: "#D8D6D2".into(),
                    width: text_w,
                    height: if ctx.is_vertical_9x16 { 0.028 } else { 0.036 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 500,
                    alignment: text_align,
                    reveal: MotionRevealMode::Fade,
                    keys: vec![
                        Keyframe {
                            at: 0.08,
                            x: text_x,
                            y: sub_y,
                            scale: 0.98,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.26,
                            x: text_x,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.86,
                            x: text_x,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: text_x,
                            y: sub_y,
                            scale: 0.98,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }
            Scene {
                title: format!("Lower Third — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::StepBadge => {
            let (badge_x, badge_w, badge_h, badge_y) = if ctx.is_vertical_9x16 {
                let y = match ctx.placement {
                    AnimationPlacement::Top | AnimationPlacement::Auto => 0.12,
                    AnimationPlacement::Center => 0.50,
                    AnimationPlacement::Bottom => {
                        if ctx.captions_enabled && ctx.captions_at_bottom {
                            0.72
                        } else {
                            0.80
                        }
                    }
                };
                // Centered pill: [0.50 - 0.37, 0.50 + 0.37] = [0.13, 0.87] within [0.08, 0.92]
                (0.50, 0.74, 0.064, y)
            } else {
                let y = match ctx.placement {
                    AnimationPlacement::Top | AnimationPlacement::Auto => 0.11,
                    AnimationPlacement::Center => 0.50,
                    AnimationPlacement::Bottom => 0.85,
                };
                // Safe left pill: [0.22 - 0.15, 0.22 + 0.15] = [0.07, 0.37] within [0.05, 0.95]
                (0.22, 0.30, 0.078, y)
            };

            let mut layers = vec![
                Layer {
                    name: "Badge Pill".into(),
                    kind: Primitive::Pill,
                    color: accent.into(),
                    width: badge_w,
                    height: badge_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 28.0,
                    shadow_opacity: 0.32,
                    shadow_blur: 14.0,
                    border_color: Some("#FBE8C2".into()),
                    border_width: 1.5,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: badge_x,
                            y: badge_y,
                            scale: 0.78,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.18,
                            x: badge_x,
                            y: badge_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.96,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: badge_x,
                            y: badge_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.96,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: badge_x,
                            y: (badge_y - 0.02).max(0.06),
                            scale: 0.9,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Step Text".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FFFFFF".into(),
                    width: badge_w * 0.86,
                    height: badge_h * 0.62,
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    letter_spacing: 1.0,
                    alignment: MotionTextAlignment::Center,
                    uppercase: true,
                    reveal: MotionRevealMode::WordPop,
                    keys: vec![
                        Keyframe {
                            at: 0.04,
                            x: badge_x,
                            y: badge_y,
                            scale: 0.86,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.20,
                            x: badge_x,
                            y: badge_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: badge_x,
                            y: badge_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: badge_x,
                            y: (badge_y - 0.02).max(0.06),
                            scale: 0.9,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            if let Some(sub_txt) = params.subtitle.map(str::trim).filter(|s| !s.is_empty()) {
                let sub_y = (badge_y + badge_h * 0.92).min(0.88);
                layers.push(Layer {
                    name: "Step Subtitle".into(),
                    kind: Primitive::Text,
                    text: sub_txt.to_string(),
                    color: "#FBE8C2".into(),
                    width: badge_w,
                    height: badge_h * 0.52,
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 700,
                    alignment: MotionTextAlignment::Center,
                    shadow_opacity: 0.55,
                    keys: vec![
                        Keyframe {
                            at: 0.10,
                            x: badge_x,
                            y: sub_y,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.26,
                            x: badge_x,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: badge_x,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: badge_x,
                            y: (sub_y - 0.015).max(0.08),
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }

            Scene {
                title: format!("Step Badge — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::ChapterCard => {
            let fg_width = if ctx.is_vertical_9x16 { 0.78 } else { 0.72 };
            let center_y = match ctx.placement {
                AnimationPlacement::Top => 0.24,
                AnimationPlacement::Bottom => 0.74,
                AnimationPlacement::Center | AnimationPlacement::Auto => 0.48,
            };
            let mut layers = vec![
                Layer {
                    name: "Backdrop".into(),
                    kind: Primitive::Rectangle,
                    color: "#141416".into(),
                    gradient_end_color: Some("#1D1B22".into()),
                    width: 1.0,
                    height: 1.0,
                    start: 0.0,
                    end: dur,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.5,
                            y: 0.5,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.15,
                            x: 0.5,
                            y: 0.5,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: 0.5,
                            y: 0.5,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.5,
                            y: 0.5,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Accent Divider".into(),
                    kind: Primitive::Pill,
                    color: accent.into(),
                    width: 0.24,
                    height: 0.010,
                    start: 0.0,
                    end: dur,
                    corner_radius: 4.0,
                    reveal: MotionRevealMode::WipeRight,
                    keys: vec![
                        Keyframe {
                            at: 0.05,
                            x: 0.5,
                            y: center_y - 0.08,
                            scale: 0.85,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.22,
                            x: 0.5,
                            y: center_y - 0.08,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: 0.5,
                            y: center_y - 0.08,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.5,
                            y: center_y - 0.08,
                            scale: 0.9,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Chapter Heading".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FBE8C2".into(),
                    width: fg_width,
                    height: if ctx.is_vertical_9x16 { 0.09 } else { 0.12 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    alignment: MotionTextAlignment::Center,
                    shadow_opacity: 0.35,
                    reveal: MotionRevealMode::SlideUpMask,
                    keys: vec![
                        Keyframe {
                            at: 0.05,
                            x: 0.5,
                            y: center_y + 0.04,
                            scale: 0.92,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.25,
                            x: 0.5,
                            y: center_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: 0.5,
                            y: center_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.5,
                            y: center_y - 0.04,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            if !sub.is_empty() {
                layers.push(Layer {
                    name: "Chapter Subtitle".into(),
                    kind: Primitive::Text,
                    text: sub.to_string(),
                    color: "#D8D6D2".into(),
                    width: fg_width * 0.9,
                    height: if ctx.is_vertical_9x16 { 0.04 } else { 0.05 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 500,
                    alignment: MotionTextAlignment::Center,
                    reveal: MotionRevealMode::Fade,
                    keys: vec![
                        Keyframe {
                            at: 0.12,
                            x: 0.5,
                            y: center_y + 0.09,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.28,
                            x: 0.5,
                            y: center_y + 0.09,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.9,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.85,
                            x: 0.5,
                            y: center_y + 0.09,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.9,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.5,
                            y: center_y + 0.09,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }
            Scene {
                title: format!("Chapter — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::HookTitleCard => {
            let safe_w = if ctx.is_vertical_9x16 { 0.78 } else { 0.62 };
            let base_y = match ctx.placement {
                AnimationPlacement::Top => 0.22,
                AnimationPlacement::Center => 0.44,
                AnimationPlacement::Bottom => {
                    if ctx.captions_enabled && ctx.captions_at_bottom {
                        0.24
                    } else {
                        0.68
                    }
                }
                AnimationPlacement::Auto => params
                    .preferred_free_y
                    .map(|y| y.clamp(0.18, 0.66))
                    .unwrap_or(if ctx.is_vertical_9x16 { 0.22 } else { 0.26 }),
            };
            let eyebrow = params
                .eyebrow
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("NEW RELEASE");
            let mut layers = vec![
                Layer {
                    name: "Hook Backdrop".into(),
                    kind: Primitive::Pill,
                    color: "#141416".into(),
                    width: safe_w,
                    height: if ctx.is_vertical_9x16 { 0.17 } else { 0.22 },
                    start: 0.0,
                    end: dur,
                    corner_radius: 22.0,
                    shadow_opacity: 0.44,
                    shadow_blur: 22.0,
                    border_color: Some(accent.into()),
                    border_width: 2.0,
                    backdrop_blur: 14.0,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.86,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.14,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Eyebrow Pill".into(),
                    kind: Primitive::Pill,
                    color: accent.into(),
                    width: if ctx.is_vertical_9x16 { 0.38 } else { 0.22 },
                    height: if ctx.is_vertical_9x16 { 0.036 } else { 0.048 },
                    start: 0.0,
                    end: dur,
                    corner_radius: 16.0,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 0.72,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.14,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 0.88,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Eyebrow Text".into(),
                    kind: Primitive::Text,
                    text: eyebrow.trim().to_string(),
                    color: "#FFFFFF".into(),
                    width: if ctx.is_vertical_9x16 { 0.34 } else { 0.20 },
                    height: if ctx.is_vertical_9x16 { 0.022 } else { 0.030 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    letter_spacing: 1.2,
                    uppercase: true,
                    alignment: MotionTextAlignment::Center,
                    keys: vec![
                        Keyframe {
                            at: 0.02,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 0.85,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.16,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y - 0.055,
                            scale: 0.90,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Hook Headline".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FBE8C2".into(),
                    width: safe_w - 0.08,
                    height: if ctx.is_vertical_9x16 { 0.072 } else { 0.095 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 900,
                    alignment: MotionTextAlignment::Center,
                    reveal: MotionRevealMode::WordPop,
                    shadow_opacity: 0.35,
                    keys: vec![
                        Keyframe {
                            at: 0.03,
                            x: 0.50,
                            y: base_y + 0.022,
                            scale: 0.88,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.18,
                            x: 0.50,
                            y: base_y + 0.022,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y + 0.022,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y + 0.022,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            if !sub.is_empty() {
                layers.push(Layer {
                    name: "Hook Subline".into(),
                    kind: Primitive::Text,
                    text: sub.to_string(),
                    color: "#D8D6D2".into(),
                    width: safe_w - 0.10,
                    height: if ctx.is_vertical_9x16 { 0.028 } else { 0.036 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 500,
                    alignment: MotionTextAlignment::Center,
                    reveal: MotionRevealMode::Fade,
                    keys: vec![
                        Keyframe {
                            at: 0.12,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.24,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.92,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }
            Scene {
                title: format!("Hook — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::BigStatCounter => {
            let safe_w = if ctx.is_vertical_9x16 { 0.74 } else { 0.46 };
            let base_y = match ctx.placement {
                AnimationPlacement::Top => 0.22,
                AnimationPlacement::Center => 0.48,
                AnimationPlacement::Bottom => {
                    if ctx.captions_enabled && ctx.captions_at_bottom {
                        0.24
                    } else {
                        0.68
                    }
                }
                AnimationPlacement::Auto => params
                    .preferred_free_y
                    .map(|y| y.clamp(0.18, 0.66))
                    .unwrap_or(if ctx.is_vertical_9x16 { 0.24 } else { 0.46 }),
            };
            let from_val = params.stat_from.unwrap_or(0.0);
            let to_val = params.stat_to.unwrap_or(10.0);
            let suffix = params.stat_suffix.unwrap_or("× FASTER");
            let cap_text = if !sub.is_empty() { sub } else { title.trim() };

            let mut layers = vec![Layer {
                name: "Stat Card".into(),
                kind: Primitive::Pill,
                color: "#141416".into(),
                width: safe_w,
                height: if ctx.is_vertical_9x16 { 0.16 } else { 0.24 },
                start: 0.0,
                end: dur,
                corner_radius: 24.0,
                shadow_opacity: 0.42,
                shadow_blur: 22.0,
                border_color: Some(accent.into()),
                border_width: 2.0,
                backdrop_blur: 14.0,
                keys: vec![
                    Keyframe {
                        at: 0.0,
                        x: 0.50,
                        y: base_y,
                        scale: 0.85,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: spring,
                    },
                    Keyframe {
                        at: 0.14,
                        x: 0.50,
                        y: base_y,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 0.94,
                        easing: smooth,
                    },
                    Keyframe {
                        at: 0.88,
                        x: 0.50,
                        y: base_y,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 0.94,
                        easing: smooth,
                    },
                    Keyframe {
                        at: 1.0,
                        x: 0.50,
                        y: base_y,
                        scale: 0.92,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: EasingCurve::Linear,
                    },
                ],
                ..Layer::default()
            }];

            // 6 smooth ease-out counter steps during the first 45% of the clip, holding final value through 100%.
            let steps = 6usize;
            let ramp_dur = (dur * 0.45).max(0.25);
            let step_dur = ramp_dur / (steps - 1) as f64;
            for step in 0..steps {
                let frac = step as f64 / (steps - 1) as f64;
                let eased = 1.0 - (1.0 - frac).powi(3);
                let val = from_val + (to_val - from_val) * eased;
                let formatted = if (to_val.fract()).abs() < 1e-3 && (from_val.fract()).abs() < 1e-3
                {
                    format!("{}{}", val.round() as i64, suffix)
                } else {
                    format!("{val:.1}{suffix}")
                };
                let s_t = if step == 0 {
                    0.0
                } else {
                    (step as f64 - 0.05) * step_dur
                }
                .min(dur - 0.05);
                let e_t = if step + 1 == steps {
                    dur
                } else {
                    ((step + 1) as f64 * step_dur).min(dur)
                };
                if e_t <= s_t + 0.01 {
                    continue;
                }
                layers.push(Layer {
                    name: if step + 1 == steps {
                        "Stat Final Value".into()
                    } else {
                        format!("Stat Step {}", step + 1)
                    },
                    kind: Primitive::Text,
                    text: formatted,
                    color: if step + 1 == steps {
                        accent.into()
                    } else {
                        "#FBE8C2".into()
                    },
                    width: safe_w - 0.08,
                    height: if ctx.is_vertical_9x16 { 0.075 } else { 0.11 },
                    start: s_t,
                    end: e_t,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 900,
                    alignment: MotionTextAlignment::Center,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: base_y - 0.022,
                            scale: if step + 1 == steps { 1.06 } else { 0.96 },
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.25,
                            x: 0.50,
                            y: base_y - 0.022,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.92,
                            x: 0.50,
                            y: base_y - 0.022,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y - 0.022,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: if step + 1 == steps { 0.0 } else { 1.0 },
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }

            layers.push(Layer {
                name: "Stat Caption".into(),
                kind: Primitive::Text,
                text: cap_text.to_string(),
                color: "#FBE8C2".into(),
                width: safe_w - 0.08,
                height: if ctx.is_vertical_9x16 { 0.030 } else { 0.042 },
                start: 0.0,
                end: dur,
                font_family: MotionFontFamily::Sans,
                font_weight: 600,
                alignment: MotionTextAlignment::Center,
                uppercase: true,
                letter_spacing: 0.8,
                keys: vec![
                    Keyframe {
                        at: 0.10,
                        x: 0.50,
                        y: base_y + 0.044,
                        scale: 0.96,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: smooth,
                    },
                    Keyframe {
                        at: 0.22,
                        x: 0.50,
                        y: base_y + 0.044,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 0.92,
                        easing: smooth,
                    },
                    Keyframe {
                        at: 0.88,
                        x: 0.50,
                        y: base_y + 0.044,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 0.92,
                        easing: smooth,
                    },
                    Keyframe {
                        at: 1.0,
                        x: 0.50,
                        y: base_y + 0.044,
                        scale: 0.96,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: EasingCurve::Linear,
                    },
                ],
                ..Layer::default()
            });

            Scene {
                title: format!("Stat — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::VsComparisonCard => {
            let left_label = params.left_label.unwrap_or("BEFORE");
            let left_text = params.left_text.unwrap_or("Manual timeline scrubbing");
            let right_label = params.right_label.unwrap_or("AFTER");
            let right_text = params.right_text.unwrap_or(title.trim());

            let (lx, ly, rx, ry, card_w, card_h) = if ctx.is_vertical_9x16 {
                let y_mid = match ctx.placement {
                    AnimationPlacement::Top => 0.22,
                    AnimationPlacement::Center => 0.44,
                    AnimationPlacement::Bottom => 0.58,
                    AnimationPlacement::Auto => params
                        .preferred_free_y
                        .map(|y| y.clamp(0.20, 0.56))
                        .unwrap_or(0.24),
                };
                // Side-by-side 2-column comparison cards inside [0.09, 0.91] ([0.285±0.195] & [0.715±0.195])
                (0.285, y_mid, 0.715, y_mid, 0.39, 0.145)
            } else {
                let y_mid = match ctx.placement {
                    AnimationPlacement::Top => 0.24,
                    AnimationPlacement::Center | AnimationPlacement::Auto => 0.50,
                    AnimationPlacement::Bottom => 0.76,
                };
                // Side-by-side 2-column cards inside [0.09, 0.91]
                (0.29, y_mid, 0.71, y_mid, 0.38, 0.22)
            };

            let mut layers = Vec::new();
            let trimmed_title = title.trim();
            if !trimmed_title.is_empty()
                && params.right_text.is_some()
                && trimmed_title != right_text
            {
                let header_y =
                    (ly - card_h * 0.5 - if ctx.is_vertical_9x16 { 0.036 } else { 0.055 })
                        .max(0.08);
                layers.push(Layer {
                    name: "VS Header".into(),
                    kind: Primitive::Text,
                    text: trimmed_title.to_string(),
                    color: "#FFFFFF".into(),
                    width: if ctx.is_vertical_9x16 { 0.78 } else { 0.70 },
                    height: if ctx.is_vertical_9x16 { 0.038 } else { 0.055 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    alignment: MotionTextAlignment::Center,
                    uppercase: true,
                    shadow_opacity: 0.55,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: header_y,
                            scale: 0.92,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.16,
                            x: 0.50,
                            y: header_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: header_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: header_y,
                            scale: 0.95,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }

            layers.extend([
                Layer {
                    name: "Before Card".into(),
                    kind: Primitive::Pill,
                    color: "#22181A".into(),
                    width: card_w,
                    height: card_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 18.0,
                    shadow_opacity: 0.34,
                    shadow_blur: 16.0,
                    border_color: Some("#EF4444".into()),
                    border_width: 1.5,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: lx,
                            y: ly,
                            scale: 0.90,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.16,
                            x: lx,
                            y: ly,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: lx,
                            y: ly,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: lx,
                            y: ly,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Before Copy".into(),
                    kind: Primitive::Text,
                    text: format!("{left_label}: {left_text}"),
                    color: "#F5D0D0".into(),
                    width: card_w - 0.06,
                    height: if ctx.is_vertical_9x16 { 0.044 } else { 0.075 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 700,
                    alignment: MotionTextAlignment::Center,
                    keys: vec![
                        Keyframe {
                            at: 0.04,
                            x: lx,
                            y: ly,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.18,
                            x: lx,
                            y: ly,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: lx,
                            y: ly,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: lx,
                            y: ly,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "After Card".into(),
                    kind: Primitive::Pill,
                    color: "#0C4714".into(),
                    width: card_w,
                    height: card_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 18.0,
                    shadow_opacity: 0.40,
                    shadow_blur: 18.0,
                    border_color: Some(accent.into()),
                    border_width: 2.0,
                    keys: vec![
                        Keyframe {
                            at: 0.08,
                            x: rx,
                            y: ry,
                            scale: 0.90,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.24,
                            x: rx,
                            y: ry,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.96,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: rx,
                            y: ry,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.96,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: rx,
                            y: ry,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "After Copy".into(),
                    kind: Primitive::Text,
                    text: format!("{right_label}: {right_text}"),
                    color: "#FBE8C2".into(),
                    width: card_w - 0.06,
                    height: if ctx.is_vertical_9x16 { 0.044 } else { 0.075 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 800,
                    alignment: MotionTextAlignment::Center,
                    keys: vec![
                        Keyframe {
                            at: 0.12,
                            x: rx,
                            y: ry,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.26,
                            x: rx,
                            y: ry,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: rx,
                            y: ry,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: rx,
                            y: ry,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ]);
            Scene {
                title: format!("VS — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::PromptCommandBar => {
            let bar_w = if ctx.is_vertical_9x16 { 0.80 } else { 0.58 };
            let bar_h = if ctx.is_vertical_9x16 { 0.078 } else { 0.105 };
            let base_y = match ctx.placement {
                AnimationPlacement::Top => 0.17,
                AnimationPlacement::Center => 0.50,
                AnimationPlacement::Bottom => {
                    if ctx.captions_enabled && ctx.captions_at_bottom {
                        0.18
                    } else {
                        0.76
                    }
                }
                AnimationPlacement::Auto => params
                    .preferred_free_y
                    .map(|y| y.clamp(0.16, 0.68))
                    .unwrap_or(if ctx.is_vertical_9x16 { 0.18 } else { 0.80 }),
            };
            let left_edge = 0.50 - bar_w * 0.5;
            let icon_x = left_edge + 0.055;
            let text_x = 0.50 + 0.03;
            let cursor_x = 0.50 + bar_w * 0.5 - 0.04;

            let layers = vec![
                Layer {
                    name: "Glass Command Bar".into(),
                    kind: Primitive::Pill,
                    color: "#141416".into(),
                    width: bar_w,
                    height: bar_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 18.0,
                    shadow_opacity: 0.45,
                    shadow_blur: 24.0,
                    border_color: Some("#383842".into()),
                    border_width: 1.5,
                    backdrop_blur: 18.0,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.92,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.14,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.94,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Command Key Icon".into(),
                    kind: Primitive::Icon,
                    icon_name: Some("command_key".into()),
                    color: accent.into(),
                    width: if ctx.is_vertical_9x16 { 0.048 } else { 0.036 },
                    height: if ctx.is_vertical_9x16 { 0.032 } else { 0.052 },
                    start: 0.0,
                    end: dur,
                    keys: vec![
                        Keyframe {
                            at: 0.04,
                            x: icon_x,
                            y: base_y,
                            scale: 0.80,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.16,
                            x: icon_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: icon_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: icon_x,
                            y: base_y,
                            scale: 0.88,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Prompt Text".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FBE8C2".into(),
                    width: bar_w - 0.15,
                    height: if ctx.is_vertical_9x16 { 0.032 } else { 0.044 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Mono,
                    font_weight: 600,
                    alignment: MotionTextAlignment::Left,
                    reveal: MotionRevealMode::Typewriter,
                    keys: vec![
                        Keyframe {
                            at: 0.06,
                            x: text_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.14,
                            x: text_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: text_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: text_x,
                            y: base_y,
                            scale: 0.98,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "Pulsing Cursor".into(),
                    kind: Primitive::Rectangle,
                    color: accent.into(),
                    width: 0.008,
                    height: if ctx.is_vertical_9x16 { 0.034 } else { 0.048 },
                    start: 0.0,
                    end: dur,
                    corner_radius: 2.0,
                    keys: vec![
                        Keyframe {
                            at: 0.10,
                            x: cursor_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: EasingCurve::Linear,
                        },
                        Keyframe {
                            at: 0.35,
                            x: cursor_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.2,
                            easing: EasingCurve::Linear,
                        },
                        Keyframe {
                            at: 0.60,
                            x: cursor_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: EasingCurve::Linear,
                        },
                        Keyframe {
                            at: 0.85,
                            x: cursor_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.2,
                            easing: EasingCurve::Linear,
                        },
                        Keyframe {
                            at: 1.0,
                            x: cursor_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            Scene {
                title: format!("Command — {}", title.trim()),
                layers,
            }
        }
        AnimationTemplateId::SocialCtaEndcard => {
            let pill_w = if ctx.is_vertical_9x16 { 0.72 } else { 0.44 };
            let pill_h = if ctx.is_vertical_9x16 { 0.074 } else { 0.105 };
            let base_y = match ctx.placement {
                AnimationPlacement::Top => 0.20,
                AnimationPlacement::Center => 0.48,
                AnimationPlacement::Bottom => {
                    if ctx.captions_enabled && ctx.captions_at_bottom {
                        0.62
                    } else {
                        0.74
                    }
                }
                AnimationPlacement::Auto => params
                    .preferred_free_y
                    .map(|y| y.clamp(0.20, 0.66))
                    .unwrap_or(0.50),
            };
            let handle_opt = params.handle.map(str::trim).filter(|s| !s.is_empty());
            let subtitle_opt = params
                .subtitle
                .map(str::trim)
                .filter(|s| !s.is_empty() && Some(*s) != handle_opt);
            let arrow_x = 0.50 + pill_w * 0.5 - 0.065;

            let mut layers = vec![
                Layer {
                    name: "CTA Pill".into(),
                    kind: Primitive::Pill,
                    color: accent.into(),
                    width: pill_w,
                    height: pill_h,
                    start: 0.0,
                    end: dur,
                    corner_radius: 32.0,
                    shadow_opacity: 0.45,
                    shadow_blur: 20.0,
                    border_color: Some("#FBE8C2".into()),
                    border_width: 1.5,
                    keys: vec![
                        Keyframe {
                            at: 0.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.80,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.18,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y,
                            scale: 0.92,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "CTA Text".into(),
                    kind: Primitive::Text,
                    text: title.trim().to_string(),
                    color: "#FFFFFF".into(),
                    width: pill_w - 0.14,
                    height: if ctx.is_vertical_9x16 { 0.036 } else { 0.048 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 900,
                    alignment: MotionTextAlignment::Center,
                    uppercase: true,
                    letter_spacing: 0.6,
                    keys: vec![
                        Keyframe {
                            at: 0.04,
                            x: 0.48,
                            y: base_y,
                            scale: 0.88,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.20,
                            x: 0.48,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.48,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.48,
                            y: base_y,
                            scale: 0.94,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
                Layer {
                    name: "CTA Arrow".into(),
                    kind: Primitive::Icon,
                    icon_name: Some("arrow_right".into()),
                    color: "#FFFFFF".into(),
                    width: if ctx.is_vertical_9x16 { 0.044 } else { 0.032 },
                    height: if ctx.is_vertical_9x16 { 0.028 } else { 0.044 },
                    start: 0.0,
                    end: dur,
                    keys: vec![
                        Keyframe {
                            at: 0.10,
                            x: arrow_x - 0.02,
                            y: base_y,
                            scale: 0.9,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: spring,
                        },
                        Keyframe {
                            at: 0.26,
                            x: arrow_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.60,
                            x: arrow_x + 0.012,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: arrow_x,
                            y: base_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 1.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: arrow_x,
                            y: base_y,
                            scale: 0.9,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                },
            ];
            if let Some(handle) = handle_opt {
                layers.push(Layer {
                    name: "CTA Handle".into(),
                    kind: Primitive::Text,
                    text: handle.to_string(),
                    color: "#FBE8C2".into(),
                    width: pill_w,
                    height: if ctx.is_vertical_9x16 { 0.030 } else { 0.042 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Mono,
                    font_weight: 700,
                    alignment: MotionTextAlignment::Center,
                    shadow_opacity: 0.55,
                    keys: vec![
                        Keyframe {
                            at: 0.14,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.28,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: base_y + 0.068,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }
            if let Some(sub_txt) = subtitle_opt {
                let sub_y = if handle_opt.is_some() {
                    (base_y + if ctx.is_vertical_9x16 { 0.106 } else { 0.122 }).min(0.89)
                } else {
                    base_y + 0.068
                };
                layers.push(Layer {
                    name: "CTA Subtitle".into(),
                    kind: Primitive::Text,
                    text: sub_txt.to_string(),
                    color: "#FBE8C2".into(),
                    width: pill_w,
                    height: if ctx.is_vertical_9x16 { 0.028 } else { 0.038 },
                    start: 0.0,
                    end: dur,
                    font_family: MotionFontFamily::Sans,
                    font_weight: 700,
                    alignment: MotionTextAlignment::Center,
                    shadow_opacity: 0.55,
                    keys: vec![
                        Keyframe {
                            at: 0.16,
                            x: 0.50,
                            y: sub_y,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.30,
                            x: 0.50,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 0.88,
                            x: 0.50,
                            y: sub_y,
                            scale: 1.0,
                            rotation: 0.0,
                            opacity: 0.95,
                            easing: smooth,
                        },
                        Keyframe {
                            at: 1.0,
                            x: 0.50,
                            y: sub_y,
                            scale: 0.96,
                            rotation: 0.0,
                            opacity: 0.0,
                            easing: EasingCurve::Linear,
                        },
                    ],
                    ..Layer::default()
                });
            }
            Scene {
                title: format!("CTA — {}", title.trim()),
                layers,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnimationEdit {
    pub before: Vec<ClipAnimation>,
    pub after: Vec<ClipAnimation>,
}

impl AnimationEdit {
    pub fn apply(&self, project: &mut super::project::Project, redo: bool) {
        let (remove, insert) = if redo {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        project
            .animations
            .retain(|a| !remove.iter().any(|old| old.scope == a.scope));
        project.animations.extend(insert.iter().cloned());
        project.animations.sort_by_key(|a| a.scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn validation_bounds_geometry_time_assets_and_the_wire_language() {
        let layer = json!({"name":"Title","kind":"text","text":"It’s live","color":"#FF5500","width":0.3,"height":0.1,"start":0.0,"end":2.0,"points":[],"keys":[{"at":0.0,"x":0.5,"y":0.5,"scale":1.0,"rotation":0.0,"opacity":1.0}]});
        let value = json!({"title":"Release","layers":[layer]});
        let scene: Scene = serde_json::from_value(value.clone()).unwrap();
        assert!(scene.validate(2.0, false).is_ok());
        assert!(scene.validate(1.99, false).is_err());
        for (field, bad) in [
            ("kind", json!("script")),
            ("color", json!("url(file)")),
            ("end", json!(-1)),
            ("kind", json!("image")),
            ("keys", json!([])),
        ] {
            let mut changed = value.clone();
            changed["layers"][0][field] = bad;
            assert!(
                serde_json::from_value::<Scene>(changed)
                    .map_or(true, |s| s.validate(2.0, false).is_err())
            );
        }
        let mut extra = value;
        extra["command"] = json!("anything");
        assert!(serde_json::from_value::<Scene>(extra).is_err());
    }
}
