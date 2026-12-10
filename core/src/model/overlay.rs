//! Multi-track B-Roll, Motion Graphic Placement & Media Overlay model (V2, V3 & V4 Word-Anchored Motion, `PRO-01` & `GFX-03`).
use super::{
    ModelError,
    graphic::{GraphicAsset, is_safe_graphic_id},
    project::Project,
    source::Source,
    word::Word,
};
use crate::{
    cutlist::{CutList, kept::RenderedTimelineClock},
    model::SourceId,
    time::{FLICKS_PER_SECOND, Time},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_MEDIA_OVERLAYS: usize = 64;
pub const MAX_OVERLAY_FADE_MS: u32 = 2000;
/// Supported overlay video layers above V1: `0` = V2, `1` = V3.
pub const MAX_OVERLAY_TRACK_INDEX: u8 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    #[default]
    Cutaway,
    FloatingCard,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CutawayMode {
    #[default]
    Overlay,
    Fullscreen,
    FloatingCard,
    SplitTopBottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayFrameStyle {
    #[default]
    None,
    RoundedShadow,
    MacosWindow,
    PhoneMockup,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KenBurnsMotion {
    #[serde(default = "default_one")]
    pub start_scale: f64,
    #[serde(default = "default_one")]
    pub end_scale: f64,
    #[serde(default)]
    pub pan_x: f64,
    #[serde(default)]
    pub pan_y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaOverlay {
    pub id: String,
    pub source_id: String,
    pub asset_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub kind: OverlayKind,
    pub start_flicks: i64,
    pub end_flicks: i64,
    /// Video overlay layer index above V1: `0` = V2, `1` = V3 (higher renders on top).
    #[serde(default)]
    pub track_index: u8,
    /// Start offset into the overlay media asset in flicks (supports left-edge trimming & splitting).
    #[serde(default)]
    pub source_offset_flicks: i64,
    /// Normalized bounding box (0..1) on the output canvas.
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default = "default_one")]
    pub width: f64,
    #[serde(default = "default_one")]
    pub height: f64,
    /// Corner radius fraction of shorter edge (`0.0..=0.5`).
    #[serde(default)]
    pub corner_radius: f64,
    /// Subtle drop shadow opacity (`0.0..=1.0`, primarily for `FloatingCard`).
    #[serde(default = "default_shadow")]
    pub shadow_opacity: f64,
    #[serde(default = "default_one")]
    pub opacity: f64,
    #[serde(default = "default_fade")]
    pub fade_ms: u32,
    #[serde(default = "default_true")]
    pub mute_overlay_audio: bool,
    /// Structured B-roll cutaway layout mode (`overlay | fullscreen | floating_card | split_top_bottom`).
    #[serde(default)]
    pub cutaway_mode: CutawayMode,
    /// Polished framing chrome (`none | rounded_shadow | macos_window | phone_mockup`).
    #[serde(default)]
    pub frame_style: OverlayFrameStyle,
    /// Optional smooth Ken Burns zoom/pan animation across the overlay interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ken_burns: Option<KenBurnsMotion>,
    /// When `true`, composites this overlay *behind* the ONNX-segmented foreground speaker (`GFX-09`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub behind_subject: bool,
    /// Optional reference to a reusable `Project.graphic_assets` definition (`GFX-03`).
    /// Multiple placements may reference the same `GraphicAsset` with `0` duplicate renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphic_asset_id: Option<String>,
    /// Declarative timeline anchor (`EditedTime`, `SourceTime`, or `TranscriptWord` ripple anchor, `GFX-03`).
    #[serde(default, skip_serializing_if = "GraphicAnchor::is_default")]
    pub anchor: GraphicAnchor,
    /// Freeform uniform scale multiplier (`0.05..=4.0`, default `1.0` — `0 ms` zero-regen transform, `GFX-03`).
    #[serde(default = "default_one", skip_serializing_if = "is_one")]
    pub scale: f64,
    /// Freeform clockwise rotation in degrees (`-360.0..=360.0`, default `0.0` — `0 ms` zero-regen transform, `GFX-03`).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub rotation_deg: f64,
    /// Non-destructive trim in-point into the rendered graphic/overlay asset in milliseconds (`GFX-03`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub source_in_ms: u64,
    /// Optional non-destructive trim out-point into the rendered graphic/overlay asset in milliseconds (`GFX-03`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_out_ms: Option<u64>,
    /// Explicit deterministic layer order within the Motion / Overlay track (`-100..=100`, higher renders on top, `GFX-03`).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub z_index: i32,
}

/// Declarative timeline anchor mode for `MediaOverlay` V4 (`GFX-03`, §8):
/// - `EditedTime`: pinned to edited sequence clock (or legacy `start_flicks` on `source_id` when `start_ms` is `None`).
/// - `SourceTime`: pinned to a specific source timestamp (`source_ms + offset_ms`), automatically shifting across cuts, splits, speed ramps, and clip reorders!
/// - `TranscriptWord`: pinned to a spoken `Word` (`word_id` or `word_index`), automatically rippling across cuts, splits, speed ramps, and clip reorders, and muting (`AnchorCut`) if the word itself is cut!
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GraphicAnchor {
    EditedTime {
        #[serde(rename = "startMs", default, skip_serializing_if = "Option::is_none")]
        start_ms: Option<u64>,
    },
    SourceTime {
        #[serde(rename = "sourceId")]
        source_id: String,
        #[serde(rename = "sourceMs")]
        source_ms: u64,
        #[serde(rename = "offsetMs", default, skip_serializing_if = "is_zero_i64")]
        offset_ms: i64,
    },
    TranscriptWord {
        #[serde(rename = "sourceId", default, skip_serializing_if = "Option::is_none")]
        source_id: Option<String>,
        #[serde(rename = "wordId", default, skip_serializing_if = "Option::is_none")]
        word_id: Option<String>,
        #[serde(rename = "wordIndex", default, skip_serializing_if = "Option::is_none")]
        word_index: Option<usize>,
        #[serde(rename = "offsetMs", default, skip_serializing_if = "is_zero_i64")]
        offset_ms: i64,
    },
}

impl Default for GraphicAnchor {
    fn default() -> Self {
        Self::EditedTime { start_ms: None }
    }
}

impl GraphicAnchor {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::EditedTime { start_ms: None })
    }

    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        match self {
            Self::EditedTime { start_ms } => {
                if let Some(ms) = start_ms
                    && *ms > 14_400_000
                {
                    return Err(ModelError::Invalid("edited_time startMs exceeds 4h limit"));
                }
            }
            Self::SourceTime {
                source_id,
                source_ms,
                offset_ms,
            } => {
                let src = sources
                    .iter()
                    .find(|s| s.id.as_uuid().to_string() == *source_id)
                    .ok_or(ModelError::Invalid("unknown source_time anchor sourceId"))?;
                let max_ms =
                    ((src.duration.0 as f64 / FLICKS_PER_SECOND as f64) * 1000.0).ceil() as u64 + 1;
                if *source_ms > max_ms || offset_ms.abs() > 3_600_000 {
                    return Err(ModelError::Invalid(
                        "source_time anchor sourceMs or offsetMs out of bounds",
                    ));
                }
            }
            Self::TranscriptWord {
                source_id,
                word_id,
                word_index,
                offset_ms,
            } => {
                if word_id.as_deref().is_none_or(|s| s.trim().is_empty()) && word_index.is_none() {
                    return Err(ModelError::Invalid(
                        "transcript_word anchor requires wordId or wordIndex",
                    ));
                }
                if let Some(sid) = source_id
                    && !sources.iter().any(|s| s.id.as_uuid().to_string() == *sid)
                {
                    return Err(ModelError::Invalid(
                        "unknown transcript_word anchor sourceId",
                    ));
                }
                if offset_ms.abs() > 3_600_000 {
                    return Err(ModelError::Invalid(
                        "transcript_word anchor offsetMs out of bounds",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedOverlayStatus {
    Active,
    /// Anchored spoken word or source timestamp lies inside a ripple-deleted cut range (§8 rule 4).
    AnchorCut,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedOverlayWindow {
    pub status: ResolvedOverlayStatus,
    pub start_ms: u64,
    pub end_ms: u64,
    pub effective_source_in_ms: u64,
    pub effective_duration_ms: u64,
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_one(v: &f64) -> bool {
    (*v - 1.0).abs() < 1e-9
}
fn is_zero_f64(v: &f64) -> bool {
    v.abs() < 1e-9
}
fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}
fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

fn default_one() -> f64 {
    1.0
}
fn default_shadow() -> f64 {
    0.35
}
fn default_fade() -> u32 {
    200
}
fn default_true() -> bool {
    true
}

impl MediaOverlay {
    /// Returns `true` when this placement uses V4 post-`xfade` sequence-clock compositing
    /// (`EditedTime { start_ms: Some(..) }`, `SourceTime`, `TranscriptWord`, or `graphic_asset_id`)
    /// so word/source anchors ripple across cuts, reorders, and `xfade`s while keeping `1.0x` graphic speed over V1 speed ramps (`GFX-03`).
    pub fn uses_post_xfade_sequence_clock(&self) -> bool {
        !self.anchor.is_default() || self.graphic_asset_id.is_some()
    }

    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() {
            return Err(ModelError::Invalid("overlay id required"));
        }
        if let Some(ref gid) = self.graphic_asset_id {
            if !is_safe_graphic_id(gid) {
                return Err(ModelError::Invalid("invalid overlay graphicAssetId"));
            }
        } else if self.asset_path.trim().is_empty() {
            return Err(ModelError::Invalid("overlay assetPath required"));
        }
        let source = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
            .ok_or(ModelError::Invalid("unknown media overlay source"))?;
        let is_legacy_source_bound = self.graphic_asset_id.is_none() && self.anchor.is_default();
        if self.start_flicks < 0
            || self.end_flicks <= self.start_flicks
            || (is_legacy_source_bound && self.end_flicks > source.duration.0)
        {
            return Err(ModelError::Invalid("media overlay interval outside source"));
        }
        if self.track_index > MAX_OVERLAY_TRACK_INDEX {
            return Err(ModelError::Invalid(
                "media overlay trackIndex must be 0 (V2) or 1 (V3)",
            ));
        }
        if self.source_offset_flicks < 0 {
            return Err(ModelError::Invalid(
                "media overlay sourceOffsetFlicks cannot be negative",
            ));
        }
        if !self.scale.is_finite()
            || !(0.05..=4.0).contains(&self.scale)
            || !self.rotation_deg.is_finite()
            || !(-360.0..=360.0).contains(&self.rotation_deg)
            || !(-100..=100).contains(&self.z_index)
        {
            return Err(ModelError::Invalid(
                "invalid media overlay V4 scale, rotationDeg, or zIndex",
            ));
        }
        if let Some(out_ms) = self.source_out_ms
            && out_ms <= self.source_in_ms
        {
            return Err(ModelError::Invalid(
                "media overlay sourceOutMs must exceed sourceInMs",
            ));
        }
        self.anchor.validate(sources)?;
        if !(-0.5..=1.0).contains(&self.x)
            || !(-0.5..=1.0).contains(&self.y)
            || !(0.05..=1.5).contains(&self.width)
            || !(0.05..=1.5).contains(&self.height)
            || !(0.0..=0.5).contains(&self.corner_radius)
            || !(0.0..=1.0).contains(&self.shadow_opacity)
            || !(0.0..=1.0).contains(&self.opacity)
            || self.fade_ms > MAX_OVERLAY_FADE_MS
        {
            return Err(ModelError::Invalid("invalid media overlay geometry/style"));
        }
        if let Some(kb) = self.ken_burns
            && (!kb.start_scale.is_finite()
                || !kb.end_scale.is_finite()
                || !(0.8..=2.5).contains(&kb.start_scale)
                || !(0.8..=2.5).contains(&kb.end_scale)
                || !kb.pan_x.is_finite()
                || !kb.pan_y.is_finite()
                || !(-0.5..=0.5).contains(&kb.pan_x)
                || !(-0.5..=0.5).contains(&kb.pan_y))
        {
            return Err(ModelError::Invalid("invalid kenBurns parameters"));
        }
        Ok(())
    }

    /// Computes effective graphic/overlay playback duration in milliseconds, honoring non-destructive
    /// `source_in_ms` / `source_out_ms` trims and `GraphicAsset.duration_ms` without re-rendering (`GFX-03`).
    pub fn effective_trimmed_duration_ms(&self, graphic_asset: Option<&GraphicAsset>) -> u64 {
        let base_ms = (((self.end_flicks - self.start_flicks).max(0) as f64
            / FLICKS_PER_SECOND as f64)
            * 1000.0)
            .round() as u64;
        let max_asset_ms = graphic_asset.map(|g| g.duration_ms).unwrap_or(u64::MAX);
        if let Some(out_ms) = self.source_out_ms {
            out_ms
                .min(max_asset_ms)
                .saturating_sub(self.source_in_ms)
                .max(1)
        } else if let Some(g) = graphic_asset {
            base_ms
                .min(g.duration_ms.saturating_sub(self.source_in_ms))
                .max(1)
        } else {
            base_ms.max(1)
        }
    }

    /// Resolves this placement onto the authoritative post-`xfade`, speed-warped, clip-reordered
    /// edited timeline clock (`GFX-03`, §8 8-mutation contract).
    ///
    /// - `TranscriptWord` & `SourceTime` anchors automatically ripple across cuts, splits, `2.0x` speed
    ///   ramps (keeping graphic animation at crisp `1.0x`!), and `SequenceInstance` clip reorders.
    /// - If the anchored spoken word or source timestamp was deleted by a cut, returns
    ///   `ResolvedOverlayStatus::AnchorCut` so the graphic cleanly mutes rather than flashing over the wrong sentence!
    pub fn resolve_edited_window_ms(
        &self,
        project: &Project,
        cuts: &CutList,
        words: &[Word],
    ) -> ResolvedOverlayWindow {
        let linked_graphic = self
            .graphic_asset_id
            .as_deref()
            .and_then(|gid| project.graphic_assets.iter().find(|g| g.id == gid));
        let eff_in_ms = self.source_in_ms
            + ((self.source_offset_flicks.max(0) as f64 / FLICKS_PER_SECOND as f64) * 1000.0)
                .round() as u64;
        let dur_ms = self.effective_trimmed_duration_ms(linked_graphic);
        let clock_opt = RenderedTimelineClock::build(project, cuts).ok();
        let timeline_cap_ms = clock_opt
            .as_ref()
            .map(|c| c.rendered_duration_ms.round() as u64)
            .unwrap_or(u64::MAX);

        match &self.anchor {
            GraphicAnchor::EditedTime { start_ms } => {
                let resolved_start = if let Some(explicit_ms) = start_ms {
                    *explicit_ms
                } else if let Some(ref clk) = clock_opt
                    && let Ok(u) = Uuid::parse_str(self.source_id.trim())
                    && let Ok(sid) = SourceId::try_from(u)
                {
                    clk.source_to_rendered(sid, Time(self.start_flicks))
                        .unwrap_or_else(|| {
                            clk.source_to_rendered_nearest(sid, Time(self.start_flicks))
                        })
                        .round()
                        .max(0.0) as u64
                } else {
                    (((self.start_flicks.max(0) as f64) / FLICKS_PER_SECOND as f64) * 1000.0)
                        .round() as u64
                };
                let end_ms = resolved_start.saturating_add(dur_ms).min(timeline_cap_ms);
                ResolvedOverlayWindow {
                    status: ResolvedOverlayStatus::Active,
                    start_ms: resolved_start.min(end_ms),
                    end_ms,
                    effective_source_in_ms: eff_in_ms,
                    effective_duration_ms: dur_ms,
                }
            }
            GraphicAnchor::SourceTime {
                source_id,
                source_ms,
                offset_ms,
            } => {
                let Some(ref clk) = clock_opt else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let Ok(u) = Uuid::parse_str(source_id.trim()) else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let Ok(sid) = SourceId::try_from(u) else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let src_flicks =
                    ((*source_ms as f64 / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;
                let Some(rendered_anchor_ms) = clk.source_to_rendered(sid, Time(src_flicks)) else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let shifted_start = (rendered_anchor_ms.round() as i64 + *offset_ms).max(0) as u64;
                let end_ms = shifted_start.saturating_add(dur_ms).min(timeline_cap_ms);
                ResolvedOverlayWindow {
                    status: if end_ms > shifted_start {
                        ResolvedOverlayStatus::Active
                    } else {
                        ResolvedOverlayStatus::AnchorCut
                    },
                    start_ms: shifted_start.min(end_ms),
                    end_ms,
                    effective_source_in_ms: eff_in_ms,
                    effective_duration_ms: dur_ms,
                }
            }
            GraphicAnchor::TranscriptWord {
                source_id,
                word_id,
                word_index,
                offset_ms,
            } => {
                let Some(ref clk) = clock_opt else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let matched_word = if let Some(wid) = word_id.as_deref().filter(|s| !s.is_empty()) {
                    words.iter().find(|w| w.word_id() == wid)
                } else if let Some(idx) = word_index {
                    if let Some(sid_filter) = source_id.as_deref().filter(|s| !s.is_empty()) {
                        words
                            .iter()
                            .filter(|w| w.source_id.as_uuid().to_string() == sid_filter)
                            .nth(*idx)
                            .or_else(|| words.get(*idx))
                    } else {
                        words.get(*idx)
                    }
                } else {
                    None
                };
                let Some(word) = matched_word else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                // Check if the anchored spoken word is kept (either its start or midpoint survives in `RenderedTimelineClock`)
                let w_start = word.range.start();
                let w_mid = Time((word.range.start().0 + word.range.end().0) / 2);
                let Some(rendered_word_ms) = clk
                    .source_to_rendered(word.source_id, w_start)
                    .or_else(|| clk.source_to_rendered(word.source_id, w_mid))
                else {
                    return ResolvedOverlayWindow {
                        status: ResolvedOverlayStatus::AnchorCut,
                        start_ms: 0,
                        end_ms: 0,
                        effective_source_in_ms: eff_in_ms,
                        effective_duration_ms: dur_ms,
                    };
                };
                let shifted_start = (rendered_word_ms.round() as i64 + *offset_ms).max(0) as u64;
                let end_ms = shifted_start.saturating_add(dur_ms).min(timeline_cap_ms);
                ResolvedOverlayWindow {
                    status: if end_ms > shifted_start {
                        ResolvedOverlayStatus::Active
                    } else {
                        ResolvedOverlayStatus::AnchorCut
                    },
                    start_ms: shifted_start.min(end_ms),
                    end_ms,
                    effective_source_in_ms: eff_in_ms,
                    effective_duration_ms: dur_ms,
                }
            }
        }
    }

    /// Evaluate effective opacity at `time_flicks` with smooth fade-in/fade-out.
    pub fn opacity_at(&self, time_flicks: i64) -> f64 {
        if time_flicks < self.start_flicks || time_flicks >= self.end_flicks {
            return 0.0;
        }
        let fade_flicks = i64::from(self.fade_ms) * (crate::time::FLICKS_PER_SECOND / 1000);
        if fade_flicks <= 0 {
            return self.opacity;
        }
        let in_t = ((time_flicks - self.start_flicks) as f64 / fade_flicks as f64).clamp(0.0, 1.0);
        let out_t = ((self.end_flicks - time_flicks) as f64 / fade_flicks as f64).clamp(0.0, 1.0);
        self.opacity * in_t.min(out_t)
    }
}

pub const MAX_REDACTION_MASKS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskEffect {
    #[default]
    Blur,
    Pixelate,
    Spotlight,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactionMask {
    pub id: String,
    pub source_id: String,
    #[serde(default)]
    pub effect: MaskEffect,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default = "default_mask_radius")]
    pub corner_radius: f64,
    /// Blur radius (px) or pixelate block scale (`1.0..=64.0`).
    #[serde(default = "default_mask_strength")]
    pub strength: f64,
    /// Outside dimming opacity for `Spotlight` (`0.0..=0.95`).
    #[serde(default = "default_dim_opacity")]
    pub dim_opacity: f64,
}

fn default_mask_radius() -> f64 {
    0.08
}
fn default_mask_strength() -> f64 {
    20.0
}
fn default_dim_opacity() -> f64 {
    0.65
}

impl RedactionMask {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() {
            return Err(ModelError::Invalid("mask id required"));
        }
        let source = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
            .ok_or(ModelError::Invalid("unknown redaction mask source"))?;
        if self.start_flicks < 0
            || self.end_flicks <= self.start_flicks
            || self.end_flicks > source.duration.0
        {
            return Err(ModelError::Invalid(
                "redaction mask interval outside source",
            ));
        }
        if !(0.0..=1.0).contains(&self.x)
            || !(0.0..=1.0).contains(&self.y)
            || !(0.01..=1.0).contains(&self.width)
            || !(0.01..=1.0).contains(&self.height)
            || !(0.0..=0.5).contains(&self.corner_radius)
            || !(1.0..=64.0).contains(&self.strength)
            || !(0.0..=0.95).contains(&self.dim_opacity)
        {
            return Err(ModelError::Invalid(
                "invalid redaction mask geometry/strength",
            ));
        }
        Ok(())
    }

    pub fn is_active_at(&self, time_flicks: i64) -> bool {
        time_flicks >= self.start_flicks && time_flicks < self.end_flicks
    }
}
