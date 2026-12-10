//! Serializable domain records. Persisted input is validated at construction/load boundaries.
pub mod ai_usage;
pub mod animation;
pub mod audio_mix;
pub mod billboard;
pub mod color;
pub mod custom_templates;
pub mod cut;
pub mod graphic;
pub mod overlay;
pub mod piece;
pub mod project;
pub mod recipe_planner;
pub mod recording_layout;
pub mod recording_look;
mod reel_direction;
pub mod reel_styles;
pub mod sequence;
pub mod slate;
pub mod source;
pub mod speed;
pub mod templates;
pub mod timed_text;
pub mod transform;
pub mod transition;
pub mod version;
pub mod vfx;
pub mod word;
pub mod zoom;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ModelError {
    #[error("invalid model: {0}")]
    Invalid(&'static str),
}

macro_rules! identifier {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(try_from = "Uuid", into = "Uuid")]
        pub struct $name(Uuid);
        impl $name {
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
            pub fn as_uuid(self) -> Uuid {
                self.0
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
        impl From<$name> for Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }
        impl TryFrom<Uuid> for $name {
            type Error = ModelError;
            fn try_from(value: Uuid) -> Result<Self, Self::Error> {
                if value.get_version_num() != 7 || value.get_variant() != uuid::Variant::RFC4122 {
                    return Err(ModelError::Invalid("expected UUID v7"));
                }
                Ok(Self(value))
            }
        }
    };
}
identifier!(ProjectId);
identifier!(SourceId);
identifier!(CutId);

pub mod personal_presets;
pub mod picture_playback;
