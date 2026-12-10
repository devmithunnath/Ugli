//! Native non-destructive Freeze-Frame Holds and Branded Outro/Intro Slate Clips (Batch 6).
use super::{ModelError, source::Source};
use crate::time::FLICKS_PER_SECOND;
use serde::{Deserialize, Serialize};

pub const MAX_FREEZE_FRAMES: usize = 32;
pub const MAX_SLATE_CLIPS: usize = 16;
pub const MIN_FREEZE_MS: u32 = 200;
pub const MAX_FREEZE_MS: u32 = 15_000;
pub const MIN_SLATE_MS: u32 = 300;
pub const MAX_SLATE_MS: u32 = 30_000;

fn is_valid_hex(hex: &str) -> bool {
    hex.len() == 7 && hex.starts_with('#') && hex.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeFramePosition {
    #[default]
    Inline,
    End,
}

/// Non-destructive freeze-frame hold that holds one video frame with silent/room-tone primary audio
/// while A2 music, SFX, and MotionScene animations continue playing across the hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreezeFrameHold {
    pub id: String,
    pub source_id: String,
    /// Source timestamp (ms) of the frozen video frame.
    pub at_ms: i64,
    /// Hold duration in milliseconds (`200..=15000`).
    pub duration_ms: u32,
    #[serde(default)]
    pub position: FreezeFramePosition,
}

impl FreezeFrameHold {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("freeze frame id is invalid"));
        }
        let Some(src) = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
        else {
            return Err(ModelError::Invalid("freeze frame sourceId does not exist"));
        };
        let src_dur_ms = (src.duration.0 as f64 * 1000.0 / FLICKS_PER_SECOND as f64).ceil() as i64;
        if self.at_ms < 0 || self.at_ms > src_dur_ms {
            return Err(ModelError::Invalid(
                "freeze frame atMs is outside source bounds",
            ));
        }
        if !(MIN_FREEZE_MS..=MAX_FREEZE_MS).contains(&self.duration_ms) {
            return Err(ModelError::Invalid(
                "freeze frame durationMs out of range (200..=15000)",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlatePosition {
    Start,
    #[default]
    End,
}

fn default_slate_bg() -> String {
    "#141416".into()
}

fn default_slate_accent() -> String {
    "#FF5500".into()
}

/// Native solid/gradient branded intro or outro slate clip on the main timeline.
/// Uses Ugli v3.0 Obsidian (`#141416`) + Pulp (`#FF5500`) defaults, is transitionable via
/// `set_transition`, and 100% undoable (`Cmd+Z`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlateClip {
    pub id: String,
    #[serde(default)]
    pub position: SlatePosition,
    /// Slate duration in milliseconds (`300..=30000`).
    pub duration_ms: u32,
    #[serde(default = "default_slate_bg")]
    pub background_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient_end_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default = "default_slate_accent")]
    pub accent_hex: String,
}

impl SlateClip {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("slate clip id is invalid"));
        }
        if !(MIN_SLATE_MS..=MAX_SLATE_MS).contains(&self.duration_ms) {
            return Err(ModelError::Invalid(
                "slate clip durationMs out of range (300..=30000)",
            ));
        }
        if !is_valid_hex(&self.background_hex) {
            return Err(ModelError::Invalid("slate backgroundHex must be #RRGGBB"));
        }
        if let Some(ref end_hex) = self.gradient_end_hex
            && !is_valid_hex(end_hex)
        {
            return Err(ModelError::Invalid("slate gradientEndHex must be #RRGGBB"));
        }
        if !is_valid_hex(&self.accent_hex) {
            return Err(ModelError::Invalid("slate accentHex must be #RRGGBB"));
        }
        if let Some(ref t) = self.title
            && t.chars().count() > 160
        {
            return Err(ModelError::Invalid("slate title exceeds 160 characters"));
        }
        if let Some(ref s) = self.subtitle
            && s.chars().count() > 240
        {
            return Err(ModelError::Invalid("slate subtitle exceeds 240 characters"));
        }
        Ok(())
    }
}
