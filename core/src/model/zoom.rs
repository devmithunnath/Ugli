//! Non-destructive screen zoom/pan keyframe model & smooth cursor evaluator (`ZOOM-02`).
use super::ModelError;
use crate::{recording::telemetry::MouseEvent, time::FLICKS_PER_SECOND};
use serde::{Deserialize, Serialize};

pub const MIN_ZOOM_SCALE: f64 = 1.02;
pub const MAX_ZOOM_SCALE: f64 = 4.0;
pub const MAX_ZOOM_SECTIONS: usize = 256;
pub const CLICK_RIPPLE_DURATION_FLICKS: i64 = FLICKS_PER_SECOND * 32 / 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomEasing {
    #[default]
    EaseInOutCubic,
    SmoothSpring,
    Linear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomOrigin {
    #[default]
    Manual,
    Auto,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomSection {
    pub id: String,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    /// Normalized screen-layer focus X in `[0.0, 1.0]`.
    pub focus_x: f64,
    /// Normalized screen-layer focus Y in `[0.0, 1.0]` (top-left origin).
    pub focus_y: f64,
    /// Zoom magnification factor in `[1.02, 4.0]`.
    pub scale: f64,
    #[serde(default = "default_ease_ms")]
    pub ease_in_ms: u32,
    #[serde(default = "default_ease_ms")]
    pub ease_out_ms: u32,
    #[serde(default)]
    pub easing: ZoomEasing,
    #[serde(default)]
    pub follow_cursor: bool,
    #[serde(default)]
    pub origin: ZoomOrigin,
    /// Optional human-readable semantic label (e.g. "Hook Punch-In").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional continuous keyframed camera motion (`ken_burns` slow drift, Batch 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_focus_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_focus_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_focus_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_focus_y: Option<f64>,
}

fn default_ease_ms() -> u32 {
    360
}

impl ZoomSection {
    pub fn validate(&self, source_duration_flicks: i64) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("zoom section id is invalid"));
        }
        if self.start_flicks < 0
            || self.end_flicks <= self.start_flicks
            || self.end_flicks > source_duration_flicks
        {
            return Err(ModelError::Invalid(
                "zoom section range exceeds source bounds",
            ));
        }
        if !self.focus_x.is_finite()
            || !self.focus_y.is_finite()
            || !(0.0..=1.0).contains(&self.focus_x)
            || !(0.0..=1.0).contains(&self.focus_y)
        {
            return Err(ModelError::Invalid(
                "zoom focus coordinates must be in [0, 1]",
            ));
        }
        let has_drift = self.start_scale.is_some()
            || self.end_scale.is_some()
            || self.start_focus_x.is_some()
            || self.start_focus_y.is_some()
            || self.end_focus_x.is_some()
            || self.end_focus_y.is_some();
        let min_scale = if has_drift { 1.0 } else { MIN_ZOOM_SCALE };
        if !self.scale.is_finite() || !(min_scale..=MAX_ZOOM_SCALE).contains(&self.scale) {
            return Err(ModelError::Invalid("zoom scale must be in [1.02, 4.0]"));
        }
        for s in [self.start_scale, self.end_scale].into_iter().flatten() {
            if !s.is_finite() || !(1.0..=MAX_ZOOM_SCALE).contains(&s) {
                return Err(ModelError::Invalid(
                    "zoom drift scale must be in [1.0, 4.0]",
                ));
            }
        }
        for c in [
            self.start_focus_x,
            self.start_focus_y,
            self.end_focus_x,
            self.end_focus_y,
        ]
        .into_iter()
        .flatten()
        {
            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                return Err(ModelError::Invalid("zoom drift focus must be in [0, 1]"));
            }
        }
        if self.ease_in_ms > 3000 || self.ease_out_ms > 3000 {
            return Err(ModelError::Invalid("zoom easing duration exceeds 3000ms"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CursorStyle {
    pub enabled: bool,
    /// Visual cursor scale multiplier (`0.5` .. `3.0`).
    pub scale: f64,
    pub smooth_motion: bool,
    pub smoothing_ms: u32,
    pub click_ripple: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_when_idle_ms: Option<u32>,
}

impl Default for CursorStyle {
    fn default() -> Self {
        Self {
            enabled: false,
            scale: 1.25,
            smooth_motion: true,
            smoothing_ms: 90,
            click_ripple: true,
            hide_when_idle_ms: Some(3000),
        }
    }
}

impl CursorStyle {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> Result<(), ModelError> {
        if !self.scale.is_finite() || !(0.5..=3.0).contains(&self.scale) {
            return Err(ModelError::Invalid("cursor scale must be in [0.5, 3.0]"));
        }
        if self.smoothing_ms > 1000 {
            return Err(ModelError::Invalid("cursor smoothing exceeds 1000ms"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ZoomViewport {
    pub scale: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub crop_x: f64,
    pub crop_y: f64,
    pub crop_width: f64,
    pub crop_height: f64,
}

impl Default for ZoomViewport {
    fn default() -> Self {
        Self {
            scale: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            crop_x: 0.0,
            crop_y: 0.0,
            crop_width: 1.0,
            crop_height: 1.0,
        }
    }
}

fn ease_value(t: f64, easing: ZoomEasing) -> f64 {
    let x = t.clamp(0.0, 1.0);
    match easing {
        ZoomEasing::Linear => x,
        ZoomEasing::EaseInOutCubic => {
            if x < 0.5 {
                4.0 * x * x * x
            } else {
                1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
            }
        }
        ZoomEasing::SmoothSpring => {
            // Critically-damped smooth quintic S-curve without harsh overshoot.
            x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
        }
    }
}

/// Evaluates the screen-layer zoom viewport at `time_flicks` on `source_id`.
/// Automatically clamps the crop rectangle inside `[0, 1]` so zooming near
/// screen corners never reveals empty background edges.
pub fn evaluate_zoom_at(
    sections: &[ZoomSection],
    source_id: &str,
    time_flicks: i64,
) -> ZoomViewport {
    evaluate_zoom_with_pointer(sections, source_id, time_flicks, None)
}
pub fn evaluate_zoom_with_pointer(
    sections: &[ZoomSection],
    source_id: &str,
    time_flicks: i64,
    pointer: Option<(f64, f64)>,
) -> ZoomViewport {
    let Some(sec) = sections.iter().find(|s| {
        s.source_id == source_id && time_flicks >= s.start_flicks && time_flicks < s.end_flicks
    }) else {
        return ZoomViewport::default();
    };

    let dur = (sec.end_flicks - sec.start_flicks).max(1) as f64;
    let local = (time_flicks - sec.start_flicks) as f64;
    let has_drift = sec.start_scale.is_some()
        || sec.end_scale.is_some()
        || sec.start_focus_x.is_some()
        || sec.start_focus_y.is_some()
        || sec.end_focus_x.is_some()
        || sec.end_focus_y.is_some();

    let (scale, focus, focus_weight) = if has_drift {
        let frac = ease_value((local / dur).clamp(0.0, 1.0), sec.easing);
        let s0 = sec.start_scale.unwrap_or(1.0);
        let s1 = sec.end_scale.unwrap_or(sec.scale);
        let fx0 = sec.start_focus_x.unwrap_or(sec.focus_x);
        let fy0 = sec.start_focus_y.unwrap_or(sec.focus_y);
        let fx1 = sec.end_focus_x.unwrap_or(sec.focus_x);
        let fy1 = sec.end_focus_y.unwrap_or(sec.focus_y);
        let sc = (s0 + (s1 - s0) * frac).clamp(1.0, MAX_ZOOM_SCALE);
        let fx = (fx0 + (fx1 - fx0) * frac).clamp(0.0, 1.0);
        let fy = (fy0 + (fy1 - fy0) * frac).clamp(0.0, 1.0);
        (
            sc,
            if sec.follow_cursor {
                pointer.unwrap_or((fx, fy))
            } else {
                (fx, fy)
            },
            1.0,
        )
    } else {
        let ease_in =
            (f64::from(sec.ease_in_ms) * FLICKS_PER_SECOND as f64 / 1000.0).min(dur * 0.30);
        let ease_out =
            (f64::from(sec.ease_out_ms) * FLICKS_PER_SECOND as f64 / 1000.0).min(dur * 0.30);
        let progress = if ease_in > 0.0 && local < ease_in {
            ease_value(local / ease_in, sec.easing)
        } else if ease_out > 0.0 && (dur - local) < ease_out {
            ease_value((dur - local) / ease_out, sec.easing)
        } else {
            1.0
        };
        let sc = 1.0 + (sec.scale - 1.0) * progress;
        let f = if sec.follow_cursor {
            pointer.unwrap_or((sec.focus_x, sec.focus_y))
        } else {
            (sec.focus_x, sec.focus_y)
        };
        (sc, f, progress)
    };
    let crop_w = (1.0 / scale).clamp(0.1, 1.0);
    let crop_h = (1.0 / scale).clamp(0.1, 1.0);
    let raw_cx = 0.5 + (focus.0 - 0.5) * focus_weight;
    let raw_cy = 0.5 + (focus.1 - 0.5) * focus_weight;
    let half_w = crop_w * 0.5;
    let half_h = crop_h * 0.5;
    let cx = raw_cx.clamp(half_w, 1.0 - half_w);
    let cy = raw_cy.clamp(half_h, 1.0 - half_h);

    ZoomViewport {
        scale,
        center_x: cx,
        center_y: cy,
        crop_x: (cx - half_w).clamp(0.0, 1.0 - crop_w),
        crop_y: (cy - half_h).clamp(0.0, 1.0 - crop_h),
        crop_width: crop_w,
        crop_height: crop_h,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CursorPose {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    /// Click ripple animation progress in `[0.0, 1.0]` when a click occurred within 320 ms.
    pub click_ripple_progress: Option<f64>,
}

/// Evaluates smoothed pointer position, idle visibility, and click ripple at `time_flicks`.
pub fn evaluate_cursor_at(
    events: &[MouseEvent],
    time_flicks: i64,
    style: &CursorStyle,
) -> Option<CursorPose> {
    if !style.enabled || events.is_empty() {
        return None;
    }
    let idx = events.partition_point(|e| e.time_flicks <= time_flicks);
    if idx == 0 {
        return None;
    }
    let latest = &events[idx - 1];
    if let Some(idle_ms) = style.hide_when_idle_ms {
        let idle_flicks = i64::from(idle_ms) * (FLICKS_PER_SECOND / 1000);
        if time_flicks - latest.time_flicks > idle_flicks {
            return None;
        }
    }

    let (x, y) = if style.smooth_motion && style.smoothing_ms > 0 {
        let win = i64::from(style.smoothing_ms) * (FLICKS_PER_SECOND / 1000);
        let start_t = time_flicks.saturating_sub(win);
        let mut wx = 0.0;
        let mut wy = 0.0;
        let mut wsum = 0.0;
        for ev in events[..idx].iter().rev() {
            if ev.time_flicks < start_t {
                break;
            }
            let age = (time_flicks - ev.time_flicks) as f64 / win.max(1) as f64;
            let weight = (1.0 - age).clamp(0.05, 1.0);
            wx += f64::from(ev.x) * weight;
            wy += f64::from(ev.y) * weight;
            wsum += weight;
        }
        if wsum > 0.0 {
            (wx / wsum, wy / wsum)
        } else {
            (f64::from(latest.x), f64::from(latest.y))
        }
    } else {
        (f64::from(latest.x), f64::from(latest.y))
    };

    let ripple = if style.click_ripple {
        events[..idx]
            .iter()
            .rev()
            .find(|e| e.kind.is_click())
            .and_then(|c| {
                let dt = time_flicks - c.time_flicks;
                if (0..=CLICK_RIPPLE_DURATION_FLICKS).contains(&dt) {
                    Some(dt as f64 / CLICK_RIPPLE_DURATION_FLICKS as f64)
                } else {
                    None
                }
            })
    } else {
        None
    };

    Some(CursorPose {
        x: x.clamp(0.0, 1.0),
        y: y.clamp(0.0, 1.0),
        scale: style.scale,
        click_ripple_progress: ripple,
    })
}
