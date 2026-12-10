//! Native `ugli-core` Pixel VFX (`ClipVfxStack`) compiled directly into 100% LGPL FFmpeg filterchains (`GFX-09`).
//!
//! Covers pixel-modifying effects that sample underlying camera frames (`camera_shake`, `punch_zoom_blur`,
//! `chromatic_aberration`, `film_grain`, `vignette`, `chroma_key`, `glitch_slice`) with keyframeable
//! `intensity` (`0.0..=1.0`), avoiding multi-gigabyte raw frame round-trips through external web renderers.

use super::{ModelError, source::Source};
use serde::{Deserialize, Serialize};

pub const MAX_CLIP_VFX_STACKS: usize = 256;
pub const MAX_EFFECTS_PER_STACK: usize = 12;
pub const MAX_VFX_KEYFRAMES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VfxEffectKind {
    CameraShake,
    PunchZoomBlur,
    ChromaticAberration,
    FilmGrain,
    Vignette,
    ChromaKey,
    GlitchSlice,
}

impl VfxEffectKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::CameraShake => "camera_shake",
            Self::PunchZoomBlur => "punch_zoom_blur",
            Self::ChromaticAberration => "chromatic_aberration",
            Self::FilmGrain => "film_grain",
            Self::Vignette => "vignette",
            Self::ChromaKey => "chroma_key",
            Self::GlitchSlice => "glitch_slice",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::CameraShake => "Camera Shake",
            Self::PunchZoomBlur => "Punch Zoom Blur",
            Self::ChromaticAberration => "Chromatic Aberration",
            Self::FilmGrain => "Film Grain",
            Self::Vignette => "Optical Vignette",
            Self::ChromaKey => "Chroma Key",
            Self::GlitchSlice => "Glitch Slice",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::CameraShake | Self::PunchZoomBlur => "Motion",
            Self::ChromaticAberration | Self::GlitchSlice => "Stylized",
            Self::FilmGrain | Self::Vignette => "Film",
            Self::ChromaKey => "Keying",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "camera_shake" | "shake" | "vfx.camera_shake" => Some(Self::CameraShake),
            "punch_zoom_blur" | "zoom_blur" | "vfx.punch_zoom_blur" => Some(Self::PunchZoomBlur),
            "chromatic_aberration" | "rgb_split" | "vfx.chromatic_aberration" => {
                Some(Self::ChromaticAberration)
            }
            "film_grain" | "grain" | "vfx.film_grain" => Some(Self::FilmGrain),
            "vignette" | "vfx.vignette" => Some(Self::Vignette),
            "chroma_key" | "green_screen" | "colorkey" | "vfx.chroma_key" => Some(Self::ChromaKey),
            "glitch_slice" | "glitch" | "vfx.glitch_slice" => Some(Self::GlitchSlice),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VfxPresetDescriptor {
    pub id: String,
    pub kind: VfxEffectKind,
    pub name: String,
    pub category: String,
    pub default_intensity: f64,
    pub description: String,
}

pub fn builtin_vfx_presets() -> Vec<VfxPresetDescriptor> {
    vec![
        VfxPresetDescriptor {
            id: "vfx.camera_shake".into(),
            kind: VfxEffectKind::CameraShake,
            name: "Camera Shake".into(),
            category: "Motion".into(),
            default_intensity: 0.45,
            description: "Deterministic handheld impact/emphasis camera shake.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.punch_zoom_blur".into(),
            kind: VfxEffectKind::PunchZoomBlur,
            name: "Punch Zoom Blur".into(),
            category: "Motion".into(),
            default_intensity: 0.50,
            description: "Energetic center punch-in with directional temporal motion trail.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.chromatic_aberration".into(),
            kind: VfxEffectKind::ChromaticAberration,
            name: "Chromatic Aberration".into(),
            category: "Stylized".into(),
            default_intensity: 0.40,
            description: "Subtle anamorphic RGB lens channel split via LGPL rgbashift.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.film_grain".into(),
            kind: VfxEffectKind::FilmGrain,
            name: "Film Grain".into(),
            category: "Film".into(),
            default_intensity: 0.30,
            description: "Organic temporal 35mm film grain texture.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.vignette".into(),
            kind: VfxEffectKind::Vignette,
            name: "Optical Vignette".into(),
            category: "Film".into(),
            default_intensity: 0.35,
            description: "Soft optical corner darkening to draw focus to the speaker.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.chroma_key".into(),
            kind: VfxEffectKind::ChromaKey,
            name: "Chroma Key".into(),
            category: "Keying".into(),
            default_intensity: 0.50,
            description: "Clean green/blue screen keyer with configurable hex color, similarity, and edge blend.".into(),
        },
        VfxPresetDescriptor {
            id: "vfx.glitch_slice".into(),
            kind: VfxEffectKind::GlitchSlice,
            name: "Glitch Slice".into(),
            category: "Stylized".into(),
            default_intensity: 0.55,
            description: "Rhythmic digital RGB displacement glitch burst for tech hooks.".into(),
        },
    ]
}

/// Keyframed intensity point (`offset_ms` relative to the clip or VFX range start).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VfxIntensityKeyframe {
    pub offset_ms: u32,
    pub intensity: f64,
}

fn default_intensity() -> f64 {
    0.5
}

fn default_true() -> bool {
    true
}

fn default_chroma_blend() -> f64 {
    0.08
}

/// Single pixel VFX stage inside a [`ClipVfxStack`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipVfxEffect {
    pub kind: VfxEffectKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Base normalized intensity (`0.0..=1.0`).
    #[serde(default = "default_intensity")]
    pub intensity: f64,
    /// Optional monotonic intensity keyframes (`offset_ms`, `intensity` in `0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyframes: Vec<VfxIntensityKeyframe>,
    /// Optional key color (`#RRGGBB`) for `ChromaKey` (defaults to `#00FF00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_color_hex: Option<String>,
    /// Optional chroma similarity (`0.01..=1.0`) for `ChromaKey`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    /// Optional edge feather blend (`0.0..=1.0`) for `ChromaKey`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend: Option<f64>,
}

impl ClipVfxEffect {
    pub fn validate(&self) -> Result<(), ModelError> {
        if !self.intensity.is_finite() || !(0.0..=1.0).contains(&self.intensity) {
            return Err(ModelError::Invalid("vfx intensity must be in 0.0..=1.0"));
        }
        if self.keyframes.len() > MAX_VFX_KEYFRAMES {
            return Err(ModelError::Invalid("vfx keyframes exceed maximum (64)"));
        }
        let mut prev_ms: Option<u32> = None;
        for kf in &self.keyframes {
            if !kf.intensity.is_finite() || !(0.0..=1.0).contains(&kf.intensity) {
                return Err(ModelError::Invalid(
                    "vfx keyframe intensity must be in 0.0..=1.0",
                ));
            }
            if let Some(p) = prev_ms
                && kf.offset_ms <= p
            {
                return Err(ModelError::Invalid(
                    "vfx keyframes must have strictly increasing offsetMs",
                ));
            }
            prev_ms = Some(kf.offset_ms);
        }
        if let Some(ref hex) = self.key_color_hex
            && parse_rgb_hex(hex).is_none()
        {
            return Err(ModelError::Invalid("vfx keyColorHex must be #RRGGBB"));
        }
        if let Some(sim) = self.similarity
            && (!sim.is_finite() || !(0.01..=1.0).contains(&sim))
        {
            return Err(ModelError::Invalid(
                "vfx chroma similarity must be in 0.01..=1.0",
            ));
        }
        if let Some(bl) = self.blend
            && (!bl.is_finite() || !(0.0..=1.0).contains(&bl))
        {
            return Err(ModelError::Invalid("vfx chroma blend must be in 0.0..=1.0"));
        }
        Ok(())
    }

    /// Evaluates effective intensity (`0.0..=1.0`) at local offset `t_ms` using linear keyframe interpolation.
    pub fn intensity_at_ms(&self, t_ms: f64) -> f64 {
        if self.keyframes.is_empty() {
            return self.intensity.clamp(0.0, 1.0);
        }
        if t_ms <= f64::from(self.keyframes[0].offset_ms) {
            return self.keyframes[0].intensity.clamp(0.0, 1.0);
        }
        for pair in self.keyframes.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let t0 = f64::from(a.offset_ms);
            let t1 = f64::from(b.offset_ms);
            if t_ms <= t1 {
                let span = (t1 - t0).max(1e-3);
                let u = ((t_ms - t0) / span).clamp(0.0, 1.0);
                return (a.intensity + (b.intensity - a.intensity) * u).clamp(0.0, 1.0);
            }
        }
        self.keyframes
            .last()
            .map(|k| k.intensity.clamp(0.0, 1.0))
            .unwrap_or_else(|| self.intensity.clamp(0.0, 1.0))
    }

    /// Peak/representative intensity across static `intensity` and `keyframes` for filter parameter sizing.
    pub fn peak_intensity(&self) -> f64 {
        if self.keyframes.is_empty() {
            self.intensity.clamp(0.0, 1.0)
        } else {
            self.keyframes
                .iter()
                .map(|k| k.intensity.clamp(0.0, 1.0))
                .fold(0.0f64, f64::max)
        }
    }

    /// Builds an FFmpeg time-varying multiplier expression `m(t)` in `[0..1]` when `keyframes` are present.
    fn ffmpeg_keyframe_envelope_expr(&self, window_offset_sec: f64) -> Option<String> {
        if self.keyframes.is_empty() {
            return None;
        }
        let peak = self.peak_intensity().max(1e-4);
        if self.keyframes.len() == 1 {
            return Some(format!(
                "{:.4}",
                (self.keyframes[0].intensity / peak).clamp(0.0, 1.0)
            ));
        }
        // Build nested `if(lt(t, t1), lerp, ...)` normalized by `peak`
        let last_norm = (self.keyframes.last().unwrap().intensity / peak).clamp(0.0, 1.0);
        let mut expr = format!("{last_norm:.4}");
        for pair in self.keyframes.windows(2).rev() {
            let t0 = window_offset_sec + f64::from(pair[0].offset_ms) / 1000.0;
            let t1 = (window_offset_sec + f64::from(pair[1].offset_ms) / 1000.0).max(t0 + 0.001);
            let v0 = (pair[0].intensity / peak).clamp(0.0, 1.0);
            let v1 = (pair[1].intensity / peak).clamp(0.0, 1.0);
            let span = t1 - t0;
            expr = format!(
                "if(lt(t,{t1:.4}),clip({v0:.4}+({v1:.4}-{v0:.4})*(t-{t0:.4})/{span:.4},0,1),{expr})"
            );
        }
        let first_t = window_offset_sec + f64::from(self.keyframes[0].offset_ms) / 1000.0;
        let first_v = (self.keyframes[0].intensity / peak).clamp(0.0, 1.0);
        Some(format!("if(lte(t,{first_t:.4}),{first_v:.4},{expr})"))
    }
}

/// Ordered pixel VFX stack scoped to a `source_id` (and optional `instance_id` / `[start_flicks, end_flicks)` sub-range).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipVfxStack {
    pub id: String,
    pub source_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Optional source-local start flicks (`None` = start of clip).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_flicks: Option<i64>,
    /// Optional source-local end flicks (`None` = end of clip).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_flicks: Option<i64>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub effects: Vec<ClipVfxEffect>,
}

impl ClipVfxStack {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("clip vfx stack id is invalid"));
        }
        let Some(src) = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
        else {
            return Err(ModelError::Invalid("unknown clip vfx stack sourceId"));
        };
        if let Some(ref inst) = self.instance_id
            && inst.trim().is_empty()
        {
            return Err(ModelError::Invalid(
                "clip vfx stack instanceId cannot be empty",
            ));
        }
        let s0 = self.start_flicks.unwrap_or(0);
        let s1 = self.end_flicks.unwrap_or(src.duration.0);
        if s0 < 0 || s1 <= s0 || s1 > src.duration.0 {
            return Err(ModelError::Invalid(
                "clip vfx stack flick window outside source duration",
            ));
        }
        if self.effects.is_empty() || self.effects.len() > MAX_EFFECTS_PER_STACK {
            return Err(ModelError::Invalid(
                "clip vfx stack effects count must be in 1..=12",
            ));
        }
        for fx in &self.effects {
            fx.validate()?;
        }
        Ok(())
    }

    /// Compiles this VFX stack into a 100% LGPL FFmpeg filterchain for a segment `[seg_start_flicks, seg_end_flicks)`.
    pub fn compile_ffmpeg_filter_for_segment(
        &self,
        seg_start_flicks: i64,
        seg_end_flicks: i64,
        width: u32,
        height: u32,
    ) -> Option<String> {
        if !self.enabled || seg_end_flicks <= seg_start_flicks {
            return None;
        }
        let fx_start = self.start_flicks.unwrap_or(seg_start_flicks);
        let fx_end = self.end_flicks.unwrap_or(seg_end_flicks);
        let ovl_start = fx_start.max(seg_start_flicks);
        let ovl_end = fx_end.min(seg_end_flicks);
        if ovl_end <= ovl_start {
            return None;
        }

        let is_subwindow = ovl_start > seg_start_flicks || ovl_end < seg_end_flicks;
        let t0_sec = (ovl_start - seg_start_flicks) as f64 / crate::time::FLICKS_PER_SECOND as f64;
        let t1_sec = (ovl_end - seg_start_flicks) as f64 / crate::time::FLICKS_PER_SECOND as f64;
        let enable_clause = if is_subwindow {
            format!(":enable='gte(t,{t0_sec:.4})*lt(t,{t1_sec:.4})'")
        } else {
            String::new()
        };

        let w = (width.max(2) / 2) * 2;
        let h = (height.max(2) / 2) * 2;
        let mut stages: Vec<String> = Vec::new();

        for fx in &self.effects {
            if !fx.enabled {
                continue;
            }
            let eff = fx.peak_intensity();
            if eff <= 0.001 {
                continue;
            }
            let kf_env = fx.ffmpeg_keyframe_envelope_expr(t0_sec.max(0.0));

            match fx.kind {
                VfxEffectKind::CameraShake => {
                    let pad_frac = (0.015 + 0.065 * eff).clamp(0.015, 0.08);
                    let big_w =
                        even_dim((f64::from(w) * (1.0 + pad_frac)).ceil() as u32).max(w + 4);
                    let big_h =
                        even_dim((f64::from(h) * (1.0 + pad_frac)).ceil() as u32).max(h + 4);
                    let max_dx = f64::from((big_w - w) / 2) * 0.92;
                    let max_dy = f64::from((big_h - h) / 2) * 0.92;
                    let env_mul = match (&kf_env, is_subwindow) {
                        (Some(e), true) => {
                            format!("*({e})*gte(t,{t0_sec:.4})*lt(t,{t1_sec:.4})")
                        }
                        (Some(e), false) => format!("*({e})"),
                        (None, true) => format!("*gte(t,{t0_sec:.4})*lt(t,{t1_sec:.4})"),
                        (None, false) => String::new(),
                    };
                    stages.push(format!(
                        "scale={big_w}:{big_h}:flags=bilinear,crop=w={w}:h={h}:x='(iw-ow)/2+{max_dx:.2}*(0.62*sin(29*t)+0.38*sin(67*t+1.3)){env_mul}':y='(ih-oh)/2+{max_dy:.2}*(0.60*cos(37*t+0.7)+0.40*sin(83*t)){env_mul}',setsar=1"
                    ));
                }
                VfxEffectKind::PunchZoomBlur => {
                    let zoom_frac = (0.03 + 0.14 * eff).clamp(0.03, 0.18);
                    let big_w =
                        even_dim((f64::from(w) * (1.0 + zoom_frac)).ceil() as u32).max(w + 4);
                    let big_h =
                        even_dim((f64::from(h) * (1.0 + zoom_frac)).ceil() as u32).max(h + 4);
                    stages.push(format!(
                        "scale={big_w}:{big_h}:flags=bilinear,crop=w={w}:h={h}:x='(iw-ow)/2':y='(ih-oh)/2',setsar=1,tmix=frames=3:weights='1 2 4'{enable_clause}"
                    ));
                }
                VfxEffectKind::ChromaticAberration => {
                    let shift = ((eff * 14.0).round() as i32).clamp(1, 18);
                    let vshift = ((eff * 4.0).round() as i32).clamp(0, 6);
                    stages.push(format!(
                        "format=rgba,rgbashift=rh={shift}:bh=-{shift}:rv={vshift}:bv=-{vshift}:edge=smear{enable_clause},format=yuv420p"
                    ));
                }
                VfxEffectKind::FilmGrain => {
                    let strength = ((eff * 26.0).round() as i32).clamp(1, 36);
                    stages.push(format!("noise=alls={strength}:allf=t+u{enable_clause}"));
                }
                VfxEffectKind::Vignette => {
                    let angle = (0.14 + eff * 0.64).clamp(0.10, 0.85);
                    stages.push(format!("vignette=angle={angle:.4}{enable_clause}"));
                }
                VfxEffectKind::ChromaKey => {
                    let hex_raw = fx
                        .key_color_hex
                        .as_deref()
                        .unwrap_or("#00FF00")
                        .trim_start_matches('#');
                    let clean_hex =
                        if hex_raw.len() == 6 && hex_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
                            hex_raw.to_ascii_uppercase()
                        } else {
                            "00FF00".to_owned()
                        };
                    let sim = fx
                        .similarity
                        .unwrap_or_else(|| (0.10 + 0.30 * eff).clamp(0.05, 0.60))
                        .clamp(0.01, 1.0);
                    let bl = fx.blend.unwrap_or(default_chroma_blend()).clamp(0.0, 1.0);
                    // Premultiply keyed pixels over black (`0x000000`) using 100% LGPLv2.1 `premultiply=inplace=1` (zero GPL `geq`/`eq`!).
                    stages.push(format!(
                        "format=rgba,colorkey=color=0x{clean_hex}:similarity={sim:.3}:blend={bl:.3}{enable_clause},premultiply=inplace=1,format=yuv420p"
                    ));
                }
                VfxEffectKind::GlitchSlice => {
                    let shift = ((4.0 + eff * 22.0).round() as i32).clamp(4, 28);
                    let g_shift = -(shift / 2).max(1);
                    let gate = if is_subwindow {
                        format!(":enable='gte(t,{t0_sec:.4})*lt(t,{t1_sec:.4})*gt(sin(23*t),0.25)'")
                    } else {
                        ":enable='gt(sin(23*t),0.25)'".to_owned()
                    };
                    stages.push(format!(
                        "format=rgba,rgbashift=rh={shift}:bh=-{shift}:gh={g_shift}:rv=2:edge=wrap{gate},format=yuv420p"
                    ));
                }
            }
        }

        if stages.is_empty() {
            None
        } else {
            Some(stages.join(","))
        }
    }
}

fn even_dim(v: u32) -> u32 {
    let e = (v.max(2) / 2) * 2;
    e.max(2)
}

fn parse_rgb_hex(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}
