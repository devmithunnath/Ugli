//! Non-destructive picture edits. All ranges are half-open flicks local to one recording.
use super::ModelError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum PictureSource {
    Screen,
    Camera,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureCrop {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureLayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub crop: Option<PictureCrop>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Fraction of the shorter edge, from square to fully rounded.
    pub radius: f64,
    pub visible: bool,
    pub fill: bool,
    pub quarter_turns: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureScene {
    pub screen: PictureLayer,
    pub camera: PictureLayer,
    pub front: PictureSource,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureLayout {
    /// Bit 0 is landscape, bit 1 is portrait. Other canvases still follow the edited view.
    #[serde(default)]
    pub explicit_canvases: u8,
    pub landscape: PictureScene,
    pub portrait: PictureScene,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureRange {
    pub start: i64,
    pub end: i64,
}

/// Maximum smooth layout transition duration in milliseconds.
pub const MAX_LAYOUT_TRANSITION_MS: u32 = 1500;
/// Maximum saved layout presets per project.
pub const MAX_LAYOUT_PRESETS: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutTransition {
    #[default]
    Cut,
    SmoothEase {
        duration_ms: u32,
    },
}

impl LayoutTransition {
    pub fn duration_ms(self) -> u32 {
        match self {
            Self::Cut => 0,
            Self::SmoothEase { duration_ms } => duration_ms,
        }
    }
    pub fn from_ms(ms: u32) -> Self {
        if ms == 0 {
            Self::Cut
        } else {
            Self::SmoothEase {
                duration_ms: ms.min(MAX_LAYOUT_TRANSITION_MS),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipCorner {
    BottomRight,
    BottomLeft,
    TopRight,
    TopLeft,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedLayoutPreset {
    pub id: String,
    pub name: String,
    pub layout: PictureLayout,
}

impl SavedLayoutPreset {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.name.trim().is_empty() || !self.layout.valid() {
            return Err(ModelError::Invalid("invalid saved layout preset"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PictureSection {
    pub range: PictureRange,
    pub layout: PictureLayout,
    /// `0` = hard cut; `1..=1500` = smooth ease-in-out transition duration in milliseconds.
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0))]
    pub transition_ms: u32,
}

impl PictureSection {
    pub fn transition(&self) -> LayoutTransition {
        LayoutTransition::from_ms(self.transition_ms)
    }
    pub fn set_transition(&mut self, transition: LayoutTransition) {
        self.transition_ms = transition.duration_ms().min(MAX_LAYOUT_TRANSITION_MS);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RecordingPictureEdits {
    pub source_id: String,
    pub default_layout: Option<PictureLayout>,
    pub sections: Vec<PictureSection>,
}

impl PictureLayout {
    pub fn valid(&self) -> bool {
        self.explicit_canvases <= 3
            && [&self.landscape, &self.portrait].into_iter().all(|scene| {
                (scene.screen.visible || scene.camera.visible)
                    && [&scene.screen, &scene.camera].into_iter().all(|p| {
                        (-4.0..=1.0).contains(&p.x)
                            && (-4.0..=1.0).contains(&p.y)
                            && (0.005..=4.0).contains(&p.width)
                            && (0.005..=4.0).contains(&p.height)
                            && (0.0..=0.5).contains(&p.radius)
                            && p.crop.as_ref().is_none_or(|c| {
                                c.x >= 0.0
                                    && c.y >= 0.0
                                    && c.width >= 0.001
                                    && c.height >= 0.001
                                    && c.x + c.width <= 1.000000001
                                    && c.y + c.height <= 1.000000001
                            })
                            && p.quarter_turns < 4
                            && p.x + p.width > 0.0
                            && p.y + p.height > 0.0
                            && p.x < 1.0
                            && p.y < 1.0
                    })
            })
    }

    pub fn preset_full_screen() -> Self {
        let full = PictureLayer {
            crop: None,
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            radius: 0.0,
            visible: true,
            fill: false,
            quarter_turns: 0,
        };
        let hidden_cam = PictureLayer {
            crop: None,
            x: 0.72,
            y: 0.68,
            width: 0.24,
            height: 0.24,
            radius: 0.5,
            visible: false,
            fill: true,
            quarter_turns: 0,
        };
        let scene = PictureScene {
            screen: full,
            camera: hidden_cam,
            front: PictureSource::Screen,
        };
        Self {
            explicit_canvases: 0,
            landscape: scene.clone(),
            portrait: scene,
        }
    }

    pub fn preset_full_camera() -> Self {
        let hidden_screen = PictureLayer {
            crop: None,
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            radius: 0.0,
            visible: false,
            fill: false,
            quarter_turns: 0,
        };
        let full_cam = PictureLayer {
            crop: None,
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            radius: 0.0,
            visible: true,
            fill: true,
            quarter_turns: 0,
        };
        let scene = PictureScene {
            screen: hidden_screen,
            camera: full_cam,
            front: PictureSource::Camera,
        };
        Self {
            explicit_canvases: 0,
            landscape: scene.clone(),
            portrait: scene,
        }
    }

    pub fn preset_pip_corner(corner: PipCorner) -> Self {
        let (x, y) = match corner {
            PipCorner::BottomRight => (0.74, 0.68),
            PipCorner::BottomLeft => (0.04, 0.68),
            PipCorner::TopRight => (0.74, 0.05),
            PipCorner::TopLeft => (0.04, 0.05),
        };
        let landscape = PictureScene {
            screen: PictureLayer {
                crop: None,
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                radius: 0.0,
                visible: true,
                fill: false,
                quarter_turns: 0,
            },
            camera: PictureLayer {
                crop: None,
                x,
                y,
                width: 0.22,
                height: 0.26,
                radius: 0.14,
                visible: true,
                fill: true,
                quarter_turns: 0,
            },
            front: PictureSource::Camera,
        };
        let portrait = PictureScene {
            screen: PictureLayer {
                crop: None,
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 0.62,
                radius: 0.0,
                visible: true,
                fill: false,
                quarter_turns: 0,
            },
            camera: PictureLayer {
                crop: None,
                x: 0.0,
                y: 0.62,
                width: 1.0,
                height: 0.38,
                radius: 0.0,
                visible: true,
                fill: true,
                quarter_turns: 0,
            },
            front: PictureSource::Camera,
        };
        Self {
            explicit_canvases: 0,
            landscape,
            portrait,
        }
    }

    pub fn preset_side_by_side() -> Self {
        let landscape = PictureScene {
            screen: PictureLayer {
                crop: None,
                x: 0.0,
                y: 0.0,
                width: 0.68,
                height: 1.0,
                radius: 0.0,
                visible: true,
                fill: false,
                quarter_turns: 0,
            },
            camera: PictureLayer {
                crop: None,
                x: 0.68,
                y: 0.0,
                width: 0.32,
                height: 1.0,
                radius: 0.0,
                visible: true,
                fill: true,
                quarter_turns: 0,
            },
            front: PictureSource::Camera,
        };
        let portrait = Self::preset_pip_corner(PipCorner::BottomRight).portrait;
        Self {
            explicit_canvases: 0,
            landscape,
            portrait,
        }
    }
}

/// Smoothly interpolate two `PictureLayer` geometries with cubic ease-in-out.
pub fn interpolate_picture_layer(
    from: &PictureLayer,
    to: &PictureLayer,
    progress: f64,
) -> PictureLayer {
    let t = progress.clamp(0.0, 1.0);
    let eased = if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    };
    let lerp = |a: f64, b: f64| a + (b - a) * eased;
    let crop = match (&from.crop, &to.crop) {
        (Some(a), Some(b)) => Some(PictureCrop {
            x: lerp(a.x, b.x),
            y: lerp(a.y, b.y),
            width: lerp(a.width, b.width),
            height: lerp(a.height, b.height),
        }),
        (Some(a), None) => (eased < 0.5).then(|| a.clone()),
        (None, Some(b)) => (eased >= 0.5).then(|| b.clone()),
        (None, None) => None,
    };
    PictureLayer {
        crop,
        x: lerp(from.x, to.x),
        y: lerp(from.y, to.y),
        width: lerp(from.width, to.width),
        height: lerp(from.height, to.height),
        radius: lerp(from.radius, to.radius),
        visible: if eased < 0.5 {
            from.visible
        } else {
            to.visible
        },
        fill: if eased < 0.5 { from.fill } else { to.fill },
        quarter_turns: if eased < 0.5 {
            from.quarter_turns
        } else {
            to.quarter_turns
        },
    }
}

/// Smoothly interpolate two `PictureScene` states across a layout transition.
pub fn interpolate_picture_scene(
    from: &PictureScene,
    to: &PictureScene,
    progress: f64,
) -> PictureScene {
    let t = progress.clamp(0.0, 1.0);
    PictureScene {
        screen: interpolate_picture_layer(&from.screen, &to.screen, t),
        camera: interpolate_picture_layer(&from.camera, &to.camera, t),
        front: if t < 0.5 { from.front } else { to.front },
    }
}

impl RecordingPictureEdits {
    pub fn empty(source_id: String) -> Self {
        Self {
            source_id,
            default_layout: None,
            sections: Vec::new(),
        }
    }
    pub fn has_crop(&self) -> bool {
        self.default_layout
            .iter()
            .chain(self.sections.iter().map(|s| &s.layout))
            .any(|l| {
                [&l.landscape, &l.portrait]
                    .iter()
                    .any(|s| s.screen.crop.is_some() || s.camera.crop.is_some())
            })
    }
    pub fn is_empty(&self) -> bool {
        self.default_layout.is_none() && self.sections.is_empty()
    }
    pub fn validate(&self, duration: i64) -> Result<(), ModelError> {
        let mut end = 0;
        if self.default_layout.as_ref().is_some_and(|l| !l.valid())
            || !self.sections.iter().all(|s| {
                let ordered = s.range.start >= end;
                end = s.range.end;
                ordered
                    && s.range.end > s.range.start
                    && s.range.end <= duration
                    && s.transition_ms <= MAX_LAYOUT_TRANSITION_MS
                    && s.layout.valid()
            })
        {
            return Err(ModelError::Invalid("invalid recording layout"));
        }
        Ok(())
    }
    /// Replace just the requested intervals. A missing range edits the inherited default.
    pub fn edited(
        &self,
        ranges: Option<Vec<PictureRange>>,
        layout: Option<PictureLayout>,
        duration: i64,
    ) -> Result<Self, ModelError> {
        let mut result = self.clone();
        if let Some(ranges) = ranges {
            if ranges.is_empty() {
                return Err(ModelError::Invalid("empty selection"));
            }
            for r in ranges {
                if r.start < 0 || r.start >= r.end || r.end > duration {
                    return Err(ModelError::Invalid("invalid layout range"));
                }
                let mut out = Vec::new();
                for s in result.sections {
                    if s.range.end <= r.start || s.range.start >= r.end {
                        out.push(s);
                        continue;
                    }
                    if s.range.start < r.start {
                        out.push(PictureSection {
                            range: PictureRange {
                                start: s.range.start,
                                end: r.start,
                            },
                            layout: s.layout.clone(),
                            transition_ms: s.transition_ms,
                        });
                    }
                    if s.range.end > r.end {
                        out.push(PictureSection {
                            range: PictureRange {
                                start: r.end,
                                end: s.range.end,
                            },
                            layout: s.layout,
                            transition_ms: s.transition_ms,
                        });
                    }
                }
                if let Some(l) = &layout {
                    out.push(PictureSection {
                        range: r,
                        layout: l.clone(),
                        transition_ms: 0,
                    });
                }
                result.sections = out;
            }
            result.sections.sort_by_key(|s| s.range.start);
            let mut merged: Vec<PictureSection> = Vec::new();
            for s in result.sections {
                if let Some(last) = merged.last_mut()
                    && last.range.end == s.range.start
                    && last.layout == s.layout
                    && last.transition_ms == s.transition_ms
                {
                    last.range.end = s.range.end;
                } else {
                    merged.push(s);
                }
            }
            result.sections = merged;
        } else {
            result.default_layout = layout;
        }
        result.validate(duration)?;
        Ok(result)
    }
}
