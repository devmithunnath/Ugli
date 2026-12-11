use super::{ModelError, SourceId};
use crate::time::{FrameRate, Time};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub size_bytes: u64,
    pub modified_at: DateTime<Utc>,
    pub duration: Time,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum FramingMode {
    #[default]
    Fit,
    Fill,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SourceFraming {
    #[serde(default)]
    pub mode: FramingMode,
    /// Normalized horizontal pan when cropped in Fill mode, in [-1.0, 1.0].
    #[serde(default)]
    pub offset_x: f64,
    /// Normalized vertical pan when cropped in Fill mode, in [-1.0, 1.0].
    #[serde(default)]
    pub offset_y: f64,
    /// Manual clockwise rotation override in degrees: 0, 90, 180, or 270.
    #[serde(default)]
    pub rotation_override: u16,
}

impl Default for SourceFraming {
    fn default() -> Self {
        Self {
            mode: FramingMode::Fit,
            offset_x: 0.0,
            offset_y: 0.0,
            rotation_override: 0,
        }
    }
}

impl SourceFraming {
    pub fn validate(&self) -> Result<(), ModelError> {
        if !self.offset_x.is_finite()
            || !self.offset_y.is_finite()
            || !(-1.0..=1.0).contains(&self.offset_x)
            || !(-1.0..=1.0).contains(&self.offset_y)
        {
            return Err(ModelError::Invalid("source framing offset out of range"));
        }
        if !matches!(self.rotation_override, 0 | 90 | 180 | 270) {
            return Err(ModelError::Invalid(
                "rotation override must be 0, 90, 180, or 270",
            ));
        }
        Ok(())
    }
}

fn default_one() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SourceData", into = "SourceData")]
pub struct Source {
    pub id: SourceId,
    pub order: u32,
    pub path: PathBuf,
    pub file_fingerprint: Fingerprint,
    pub duration: Time,
    pub frame_rate: FrameRate,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub display_width: u32,
    #[serde(default)]
    pub display_height: u32,
    #[serde(default)]
    pub rotation_degrees: u16,
    #[serde(default)]
    pub mirrored: bool,
    #[serde(default = "default_one")]
    pub pixel_aspect_num: u32,
    #[serde(default = "default_one")]
    pub pixel_aspect_den: u32,
    #[serde(default)]
    pub is_hdr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation_warning: Option<String>,
    #[serde(default)]
    pub framing: SourceFraming,
    pub has_audio: bool,
    pub creation_time: Option<DateTime<Utc>>,
    pub variable_frame_rate: bool,
}
#[derive(Serialize, Deserialize)]
struct SourceData {
    id: SourceId,
    order: u32,
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_path: Option<String>,
    file_fingerprint: Fingerprint,
    duration: Time,
    frame_rate: FrameRate,
    width: u32,
    height: u32,
    #[serde(default)]
    display_width: u32,
    #[serde(default)]
    display_height: u32,
    #[serde(default)]
    rotation_degrees: u16,
    #[serde(default)]
    mirrored: bool,
    #[serde(default = "default_one")]
    pixel_aspect_num: u32,
    #[serde(default = "default_one")]
    pixel_aspect_den: u32,
    #[serde(default)]
    is_hdr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orientation_warning: Option<String>,
    #[serde(default)]
    framing: SourceFraming,
    has_audio: bool,
    creation_time: Option<DateTime<Utc>>,
    variable_frame_rate: bool,
}
impl TryFrom<SourceData> for Source {
    type Error = ModelError;
    fn try_from(data: SourceData) -> Result<Self, Self::Error> {
        let display_width = if data.display_width > 0 {
            data.display_width
        } else {
            data.width
        };
        let display_height = if data.display_height > 0 {
            data.display_height
        } else {
            data.height
        };
        let pixel_aspect_num = if data.pixel_aspect_num > 0 {
            data.pixel_aspect_num
        } else {
            1
        };
        let pixel_aspect_den = if data.pixel_aspect_den > 0 {
            data.pixel_aspect_den
        } else {
            1
        };
        let source = Self {
            id: data.id,
            order: data.order,
            path: data.path,
            file_fingerprint: data.file_fingerprint,
            duration: data.duration,
            frame_rate: data.frame_rate,
            width: data.width,
            height: data.height,
            display_width,
            display_height,
            rotation_degrees: data.rotation_degrees,
            mirrored: data.mirrored,
            pixel_aspect_num,
            pixel_aspect_den,
            is_hdr: data.is_hdr,
            orientation_warning: data.orientation_warning,
            framing: data.framing,
            has_audio: data.has_audio,
            creation_time: data.creation_time,
            variable_frame_rate: data.variable_frame_rate,
        };
        source.validate()?;
        Ok(source)
    }
}

impl From<Source> for SourceData {
    fn from(source: Source) -> Self {
        let display_path = Some(crate::settings::paths::normalize_display_path(&source.path));
        Self {
            id: source.id,
            order: source.order,
            path: source.path,
            display_path,
            file_fingerprint: source.file_fingerprint,
            duration: source.duration,
            frame_rate: source.frame_rate,
            width: source.width,
            height: source.height,
            display_width: source.display_width,
            display_height: source.display_height,
            rotation_degrees: source.rotation_degrees,
            mirrored: source.mirrored,
            pixel_aspect_num: source.pixel_aspect_num,
            pixel_aspect_den: source.pixel_aspect_den,
            is_hdr: source.is_hdr,
            orientation_warning: source.orientation_warning,
            framing: source.framing,
            has_audio: source.has_audio,
            creation_time: source.creation_time,
            variable_frame_rate: source.variable_frame_rate,
        }
    }
}

impl Source {
    /// Returns the stored source reference only when this host can address it directly.
    /// A project from another operating system can be edited offline and relinked.
    pub fn local_path(&self) -> Option<&Path> {
        self.path.is_absolute().then_some(self.path.as_path())
    }

    /// Portable forward-slash path stripped of Windows `\\?\` verbatim prefixes.
    pub fn display_path(&self) -> String {
        crate::settings::paths::normalize_display_path(&self.path)
    }

    /// Display dimensions after applying any user manual rotation override.
    pub fn effective_display_size(&self) -> (u32, u32) {
        let w = if self.display_width > 0 {
            self.display_width
        } else {
            self.width
        };
        let h = if self.display_height > 0 {
            self.display_height
        } else {
            self.height
        };
        if self.framing.rotation_override % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        if self.local_path().is_none() && !is_foreign_absolute_reference(&self.path) {
            return Err(ModelError::Invalid("source path must be absolute"));
        }
        if self.duration <= Time::ZERO || self.file_fingerprint.duration != self.duration {
            return Err(ModelError::Invalid(
                "invalid source duration or fingerprint",
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(ModelError::Invalid("empty video dimensions"));
        }
        if self.display_width == 0 || self.display_height == 0 {
            return Err(ModelError::Invalid("empty display dimensions"));
        }
        if !matches!(self.rotation_degrees, 0 | 90 | 180 | 270) {
            return Err(ModelError::Invalid(
                "rotation degrees must be 0, 90, 180, or 270",
            ));
        }
        if self.pixel_aspect_num == 0 || self.pixel_aspect_den == 0 {
            return Err(ModelError::Invalid("invalid pixel aspect ratio"));
        }
        self.framing.validate()?;
        Ok(())
    }
}

fn is_foreign_absolute_reference(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if cfg!(windows) {
        // A POSIX root carries no Windows drive. Never resolve it on the current drive.
        return raw.starts_with('/') && !raw.starts_with("//");
    }
    let portable = crate::settings::paths::normalize_display_path_str(raw);
    let bytes = portable.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/" {
        return true;
    }
    let Some(unc) = portable.strip_prefix("//") else {
        return false;
    };
    let mut parts = unc.split('/');
    let host = parts.next().unwrap_or_default();
    !host.is_empty()
        && host != "."
        && host != "?"
        && parts.next().is_some_and(|share| !share.is_empty())
}
