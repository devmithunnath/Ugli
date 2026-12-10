//! Clip-to-clip NLE transition model, safe duration clamping, and FFmpeg xfade planning (D53).
use super::ModelError;
use serde::{Deserialize, Serialize};

pub const MIN_TRANSITION_MS: u32 = 150;
pub const MAX_TRANSITION_MS: u32 = 1500;
pub const DEFAULT_TRANSITION_MS: u32 = 400;
pub const MAX_TRANSITIONS: usize = 256;
pub const MIN_ADJACENT_CLIP_FOR_TRANSITION_MS: i64 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    CrossDissolve,
    DipToBlack,
    DipToWhite,
    SlideLeft,
    SlideRight,
    WipeLeft,
    ZoomIn,
    SmoothBlur,
    CircleOpen,
    Radial,
    SmoothUp,
}

impl TransitionKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::CrossDissolve => "cross_dissolve",
            Self::DipToBlack => "dip_to_black",
            Self::DipToWhite => "dip_to_white",
            Self::SlideLeft => "slide_left",
            Self::SlideRight => "slide_right",
            Self::WipeLeft => "wipe_left",
            Self::ZoomIn => "zoom_in",
            Self::SmoothBlur => "smooth_blur",
            Self::CircleOpen => "circle_open",
            Self::Radial => "radial",
            Self::SmoothUp => "smooth_up",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::CrossDissolve => "Cross Dissolve",
            Self::DipToBlack => "Dip to Black",
            Self::DipToWhite => "Dip to White",
            Self::SlideLeft => "Slide Left",
            Self::SlideRight => "Slide Right",
            Self::WipeLeft => "Wipe Left",
            Self::ZoomIn => "Zoom In",
            Self::SmoothBlur => "Smooth Blur",
            Self::CircleOpen => "Circle Open",
            Self::Radial => "Radial Wipe",
            Self::SmoothUp => "Smooth Up",
        }
    }

    pub fn ffmpeg_xfade_name(self) -> &'static str {
        match self {
            Self::CrossDissolve => "fade",
            Self::DipToBlack => "fadeblack",
            Self::DipToWhite => "fadewhite",
            Self::SlideLeft => "slideleft",
            Self::SlideRight => "slideright",
            Self::WipeLeft => "wipeleft",
            Self::ZoomIn => "zoomin",
            Self::SmoothBlur => "smoothleft",
            Self::CircleOpen => "circleopen",
            Self::Radial => "radial",
            Self::SmoothUp => "smoothup",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "cross_dissolve" | "dissolve" | "fade" => Some(Self::CrossDissolve),
            "dip_to_black" | "fadeblack" | "black" => Some(Self::DipToBlack),
            "dip_to_white" | "fadewhite" | "white" => Some(Self::DipToWhite),
            "slide_left" | "slideleft" => Some(Self::SlideLeft),
            "slide_right" | "slideright" => Some(Self::SlideRight),
            "wipe_left" | "wipeleft" => Some(Self::WipeLeft),
            "zoom_in" | "zoomin" => Some(Self::ZoomIn),
            "smooth_blur" | "blur" | "smoothleft" => Some(Self::SmoothBlur),
            "circle_open" | "circleopen" => Some(Self::CircleOpen),
            "radial" | "radial_wipe" => Some(Self::Radial),
            "smooth_up" | "smoothup" => Some(Self::SmoothUp),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TransitionPreset {
    pub id: String,
    pub kind: TransitionKind,
    pub name: String,
    pub category: String,
    pub default_duration_ms: u32,
    pub description: String,
    pub ffmpeg_name: String,
}

/// Curated, high-craft built-in transition presets shared across UI, Agent, and MCP.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn builtin_transition_presets() -> Vec<TransitionPreset> {
    vec![
        TransitionPreset {
            id: TransitionKind::CrossDissolve.id().into(),
            kind: TransitionKind::CrossDissolve,
            name: "Cross Dissolve".into(),
            category: "Classic".into(),
            default_duration_ms: 400,
            description: "Smooth opacity blend between clips.".into(),
            ffmpeg_name: TransitionKind::CrossDissolve.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::DipToBlack.id().into(),
            kind: TransitionKind::DipToBlack,
            name: "Dip to Black".into(),
            category: "Classic".into(),
            default_duration_ms: 500,
            description: "Clean chapter fade through obsidian black.".into(),
            ffmpeg_name: TransitionKind::DipToBlack.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::DipToWhite.id().into(),
            kind: TransitionKind::DipToWhite,
            name: "Dip to White".into(),
            category: "Classic".into(),
            default_duration_ms: 450,
            description: "Crisp flash dip through bright white.".into(),
            ffmpeg_name: TransitionKind::DipToWhite.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::SlideLeft.id().into(),
            kind: TransitionKind::SlideLeft,
            name: "Slide Left".into(),
            category: "Motion".into(),
            default_duration_ms: 350,
            description: "Incoming clip glides in from the right.".into(),
            ffmpeg_name: TransitionKind::SlideLeft.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::SlideRight.id().into(),
            kind: TransitionKind::SlideRight,
            name: "Slide Right".into(),
            category: "Motion".into(),
            default_duration_ms: 350,
            description: "Incoming clip glides in from the left.".into(),
            ffmpeg_name: TransitionKind::SlideRight.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::WipeLeft.id().into(),
            kind: TransitionKind::WipeLeft,
            name: "Wipe Left".into(),
            category: "Motion".into(),
            default_duration_ms: 350,
            description: "Sharp horizontal reveal across the seam.".into(),
            ffmpeg_name: TransitionKind::WipeLeft.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::ZoomIn.id().into(),
            kind: TransitionKind::ZoomIn,
            name: "Zoom In".into(),
            category: "Stylish".into(),
            default_duration_ms: 320,
            description: "Energetic punch-in cut for viral reels.".into(),
            ffmpeg_name: TransitionKind::ZoomIn.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::SmoothBlur.id().into(),
            kind: TransitionKind::SmoothBlur,
            name: "Smooth Blur".into(),
            category: "Stylish".into(),
            default_duration_ms: 380,
            description: "Soft motion-blurred glide across scenes.".into(),
            ffmpeg_name: TransitionKind::SmoothBlur.ffmpeg_xfade_name().into(),
        },
    ]
}

/// Complete 11-preset transition catalog including `GFX-09` short-form transitions
/// (`circle_open`, `radial`, `smooth_up`) while keeping Studio's 8-preset UniFFI slice untouched.
pub fn builtin_all_transition_presets() -> Vec<TransitionPreset> {
    let mut list = builtin_transition_presets();
    list.extend([
        TransitionPreset {
            id: TransitionKind::CircleOpen.id().into(),
            kind: TransitionKind::CircleOpen,
            name: "Circle Open".into(),
            category: "Stylish".into(),
            default_duration_ms: 360,
            description: "Expanding circular iris reveal from center.".into(),
            ffmpeg_name: TransitionKind::CircleOpen.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::Radial.id().into(),
            kind: TransitionKind::Radial,
            name: "Radial Wipe".into(),
            category: "Motion".into(),
            default_duration_ms: 380,
            description: "Dynamic clock-hand radial sweep across the seam.".into(),
            ffmpeg_name: TransitionKind::Radial.ffmpeg_xfade_name().into(),
        },
        TransitionPreset {
            id: TransitionKind::SmoothUp.id().into(),
            kind: TransitionKind::SmoothUp,
            name: "Smooth Up".into(),
            category: "Stylish".into(),
            default_duration_ms: 340,
            description: "Vertical short-form swipe upward with smooth ease.".into(),
            ffmpeg_name: TransitionKind::SmoothUp.ffmpeg_xfade_name().into(),
        },
    ]);
    list
}

/// Persisted transition anchored on the seam between kept clip `seam_index` and `seam_index + 1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipTransition {
    pub id: String,
    /// 0-based seam between kept clip `seam_index` and `seam_index + 1`.
    pub seam_index: u32,
    pub kind: TransitionKind,
    #[serde(default = "default_transition_ms")]
    pub duration_ms: u32,
    /// Optional left/right sequence instance IDs anchoring this transition across instance reorders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_instance_id: Option<String>,
    /// Optional human-readable semantic label (e.g. "Hook to Demo Whip").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional J-cut: incoming clip audio leads early under outgoing video (`0..=2000` ms, Batch 10).
    #[serde(default)]
    pub audio_lead_in_ms: u32,
    /// Optional L-cut: outgoing clip audio trails under incoming video (`0..=2000` ms, Batch 10).
    #[serde(default)]
    pub audio_trail_ms: u32,
    /// Optional straight-alpha stinger overlay asset path centered on the seam timestamp (`GFX-09`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stinger_overlay_path: Option<String>,
    /// Optional synced CC0 whoosh/transition SFX catalog ID paired to the seam (`GFX-09`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_sfx_id: Option<String>,
}

fn default_transition_ms() -> u32 {
    DEFAULT_TRANSITION_MS
}

impl ClipTransition {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("transition id is invalid"));
        }
        if !(MIN_TRANSITION_MS..=MAX_TRANSITION_MS).contains(&self.duration_ms) {
            return Err(ModelError::Invalid(
                "transition durationMs out of range (150..=1500)",
            ));
        }
        if self.audio_lead_in_ms > 2000 || self.audio_trail_ms > 2000 {
            return Err(ModelError::Invalid(
                "audioLeadInMs and audioTrailMs must be <= 2000",
            ));
        }
        if let Some(ref stinger) = self.stinger_overlay_path
            && (stinger.trim().is_empty() || stinger.contains('\0'))
        {
            return Err(ModelError::Invalid(
                "transition stingerOverlayPath is invalid",
            ));
        }
        if let Some(ref sfx) = self.paired_sfx_id
            && (sfx.trim().is_empty() || sfx.len() > 128)
        {
            return Err(ModelError::Invalid("transition pairedSfxId is invalid"));
        }
        Ok(())
    }
}

/// Safe, clamped transition timing resolved against the live kept-clip durations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTransition {
    pub id: String,
    pub seam_index: u32,
    pub kind: TransitionKind,
    pub ffmpeg_name: String,
    pub requested_duration_ms: u32,
    /// Clamped strictly <= 45% of the shorter adjacent clip so timing can never invert.
    pub effective_duration_ms: u32,
    /// Cumulative start time of the xfade window on the transitioned timeline in ms.
    pub xfade_offset_ms: i64,
}

/// Resolve and clamp all transitions against ordered kept clip durations (in milliseconds).
/// Seams whose adjacent clip is shorter than `MIN_ADJACENT_CLIP_FOR_TRANSITION_MS` are safely omitted.
pub fn resolve_effective_transitions(
    kept_durations_ms: &[i64],
    transitions: &[ClipTransition],
) -> Vec<ResolvedTransition> {
    if kept_durations_ms.len() < 2 || transitions.is_empty() {
        return Vec::new();
    }
    let mut resolved = Vec::new();
    let mut cumulative_ms: i64 = 0;

    for seam in 0..(kept_durations_ms.len() - 1) {
        let left_ms = kept_durations_ms[seam].max(0);
        let right_ms = kept_durations_ms[seam + 1].max(0);
        cumulative_ms += left_ms;

        if let Some(tr) = transitions.iter().find(|t| t.seam_index as usize == seam)
            && left_ms >= MIN_ADJACENT_CLIP_FOR_TRANSITION_MS
            && right_ms >= MIN_ADJACENT_CLIP_FOR_TRANSITION_MS
        {
            let max_safe = ((left_ms.min(right_ms) as f64) * 0.45).floor() as u32;
            let eff = tr.duration_ms.min(max_safe);
            if eff >= 100 {
                let offset_ms = (cumulative_ms - i64::from(eff)).max(0);
                resolved.push(ResolvedTransition {
                    id: tr.id.clone(),
                    seam_index: tr.seam_index,
                    kind: tr.kind,
                    ffmpeg_name: tr.kind.ffmpeg_xfade_name().into(),
                    requested_duration_ms: tr.duration_ms,
                    effective_duration_ms: eff,
                    xfade_offset_ms: offset_ms,
                });
                cumulative_ms -= i64::from(eff);
            }
        }
    }
    resolved
}
