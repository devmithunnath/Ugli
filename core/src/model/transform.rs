//! Non-destructive freeform V1 clip spatial & opacity transform model (`LITE-10`).
//!
//! Stored on `Project.clip_transforms` (`#[serde(default)]`) so the host's
//! `SourceFraming` UniFFI record remains 100% binary-compatible while Ugli Core & MCP
//! agents gain continuous V1 `scale`, `x`, `y`, `rotationDegrees`, and `opacity` control.

use super::{ModelError, source::Source};
use serde::{Deserialize, Serialize};

pub const MAX_CLIP_TRANSFORMS: usize = 128;
pub const MIN_CLIP_SCALE: f64 = 0.1;
pub const MAX_CLIP_SCALE: f64 = 4.0;
pub const MIN_CLIP_OFFSET: f64 = -1.0;
pub const MAX_CLIP_OFFSET: f64 = 1.0;
pub const MIN_CLIP_ROTATION_DEG: f64 = -180.0;
pub const MAX_CLIP_ROTATION_DEG: f64 = 180.0;

fn default_one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V1ClipTransform {
    pub source_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Multiplier relative to framed V1 canvas (`0.1..=4.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub scale: f64,
    /// Normalized horizontal center translation (`-1.0..=1.0`, `0.0` = centered, `+0.25` = +25% canvas width).
    #[serde(default)]
    pub x: f64,
    /// Normalized vertical center translation (`-1.0..=1.0`, `0.0` = centered, `+0.25` = +25% canvas height).
    #[serde(default)]
    pub y: f64,
    /// Continuous clockwise tilt in degrees (`-180.0..=180.0`, default `0.0`).
    #[serde(default)]
    pub rotation_degrees: f64,
    /// Opacity over Obsidian `#141416` canvas backdrop (`0.0..=1.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub opacity: f64,
}

impl V1ClipTransform {
    pub fn identity(source_id: String, instance_id: Option<String>) -> Self {
        Self {
            source_id,
            instance_id,
            scale: 1.0,
            x: 0.0,
            y: 0.0,
            rotation_degrees: 0.0,
            opacity: 1.0,
        }
    }

    pub fn is_identity(&self) -> bool {
        (self.scale - 1.0).abs() <= 1e-4
            && self.x.abs() <= 1e-4
            && self.y.abs() <= 1e-4
            && self.rotation_degrees.abs() <= 1e-3
            && (self.opacity - 1.0).abs() <= 1e-4
    }

    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if !sources
            .iter()
            .any(|s| s.id.as_uuid().to_string() == self.source_id)
        {
            return Err(ModelError::Invalid("unknown clip transform source"));
        }
        if let Some(ref inst) = self.instance_id
            && (inst.trim().is_empty() || inst.len() > 128)
        {
            return Err(ModelError::Invalid("invalid clip transform instanceId"));
        }
        if !self.scale.is_finite() || !(MIN_CLIP_SCALE..=MAX_CLIP_SCALE).contains(&self.scale) {
            return Err(ModelError::Invalid(
                "clip transform scale must be in [0.1, 4.0]",
            ));
        }
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !(MIN_CLIP_OFFSET..=MAX_CLIP_OFFSET).contains(&self.x)
            || !(MIN_CLIP_OFFSET..=MAX_CLIP_OFFSET).contains(&self.y)
        {
            return Err(ModelError::Invalid(
                "clip transform x/y offset must be in [-1.0, 1.0]",
            ));
        }
        if !self.rotation_degrees.is_finite()
            || !(MIN_CLIP_ROTATION_DEG..=MAX_CLIP_ROTATION_DEG).contains(&self.rotation_degrees)
        {
            return Err(ModelError::Invalid(
                "clip transform rotationDegrees must be in [-180.0, 180.0]",
            ));
        }
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return Err(ModelError::Invalid(
                "clip transform opacity must be in [0.0, 1.0]",
            ));
        }
        Ok(())
    }
}

/// Parse a segment-span synthetic instance ID (`"seg:<source_id>:<start_flicks>:<end_flicks>"`).
pub fn parse_span_instance_id(instance_id: &str) -> Option<(i64, i64)> {
    let rest = instance_id.strip_prefix("seg:")?;
    let mut parts = rest.rsplitn(3, ':');
    let end_f: i64 = parts.next()?.parse().ok()?;
    let start_f: i64 = parts.next()?.parse().ok()?;
    let _sid = parts.next()?;
    (end_f > start_f).then_some((start_f, end_f))
}

/// Resolve the active `V1ClipTransform` for `(source_id, instance_id)` (preferring an exact
/// `instance_id` match before falling back to a source-wide entry where `instance_id` is `None`).
pub fn resolve_clip_transform<'a>(
    transforms: &'a [V1ClipTransform],
    source_id: &str,
    instance_id: Option<&str>,
) -> Option<&'a V1ClipTransform> {
    if let Some(inst) = instance_id
        && let Some(exact) = transforms
            .iter()
            .find(|t| t.source_id == source_id && t.instance_id.as_deref() == Some(inst))
    {
        return (!exact.is_identity()).then_some(exact);
    }
    transforms
        .iter()
        .find(|t| t.source_id == source_id && t.instance_id.is_none())
        .filter(|t| !t.is_identity())
}

/// Resolve the active `V1ClipTransform` for a playable segment `[start_flicks, end_flicks)` on `source_id`,
/// matching exact `instance_id`, overlapping `"seg:<sid>:<start>:<end>"` span IDs, or source-wide `None`.
pub fn resolve_clip_transform_for_span<'a>(
    transforms: &'a [V1ClipTransform],
    source_id: &str,
    instance_id: Option<&str>,
    start_flicks: i64,
    end_flicks: i64,
) -> Option<&'a V1ClipTransform> {
    if let Some(inst) = instance_id
        && let Some(exact) = transforms
            .iter()
            .find(|t| t.source_id == source_id && t.instance_id.as_deref() == Some(inst))
    {
        return (!exact.is_identity()).then_some(exact);
    }
    if end_flicks > start_flicks
        && let Some(span_match) = transforms.iter().find(|t| {
            t.source_id == source_id
                && t.instance_id
                    .as_deref()
                    .and_then(parse_span_instance_id)
                    .is_some_and(|(sf, ef)| sf < end_flicks && ef > start_flicks)
        })
    {
        return (!span_match.is_identity()).then_some(span_match);
    }
    transforms
        .iter()
        .find(|t| t.source_id == source_id && t.instance_id.is_none())
        .filter(|t| !t.is_identity())
}
