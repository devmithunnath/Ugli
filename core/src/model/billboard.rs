//! Editable Billboard artwork for a single sequence occurrence. Frame coordinates are percentages
//! of the upright canvas measured from its upper-left corner.
use crate::model::ModelError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entrance {
    #[default]
    Left,
    Right,
    Still,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillboardScene {
    pub headline: String,
    pub caption: String,
    pub fill: String,
    pub x: u8,
    pub y: u8,
    pub caption_y: u8,
    pub behind: bool,
    pub entrance: Entrance,
    pub delay_ms: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub word_starts_ms: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_clip_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub punch_in_source_flicks: Option<i64>,
}

impl BillboardScene {
    pub fn new(headline: String, caption: String) -> Self {
        Self {
            headline,
            caption,
            fill: "#ECFF38".into(),
            x: 50,
            y: 24,
            caption_y: 73,
            behind: true,
            entrance: Entrance::Left,
            delay_ms: 0,
            word_starts_ms: Vec::new(),
            sound_clip_id: None,
            punch_in_source_flicks: None,
        }
    }
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.word_starts_ms.len() > 512
            || !self.word_starts_ms.is_sorted()
            || self.word_starts_ms.last().is_some_and(|t| *t > 180_000)
            || self.headline.chars().count() > 96
            || self.caption.chars().count() > 512
            || self.fill.len() != 7
            || !self.fill.starts_with('#')
            || !self.fill[1..].bytes().all(|b| b.is_ascii_hexdigit())
            || !(10..=90).contains(&self.x)
            || !(10..=85).contains(&self.y)
            || !(18..=91).contains(&self.caption_y)
            || self.delay_ms > 800
        {
            return Err(ModelError::Invalid(
                "invalid Billboard text, color, position or delay",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerEdit {
    pub instance_id: String,
    pub headline: Option<String>,
    pub caption: Option<String>,
    pub fill: Option<String>,
    pub x: Option<u8>,
    pub y: Option<u8>,
    pub caption_y: Option<u8>,
    pub behind: Option<bool>,
    pub entrance: Option<Entrance>,
    pub delay_ms: Option<u16>,
    pub punch_in_source_flicks: Option<i64>,
}

impl LayerEdit {
    pub fn changes_artwork(&self) -> bool {
        self.fill.is_some()
            || self.x.is_some()
            || self.y.is_some()
            || self.caption_y.is_some()
            || self.behind.is_some()
            || self.entrance.is_some()
            || self.delay_ms.is_some()
    }

    pub fn apply(&self, scene: &mut BillboardScene) -> Result<(), ModelError> {
        if self.headline.is_none()
            && self.caption.is_none()
            && self.fill.is_none()
            && self.x.is_none()
            && self.y.is_none()
            && self.caption_y.is_none()
            && self.behind.is_none()
            && self.entrance.is_none()
            && self.delay_ms.is_none()
            && self.punch_in_source_flicks.is_none()
        {
            return Err(ModelError::Invalid("select a Billboard property to change"));
        }
        if let Some(v) = &self.headline {
            scene.headline.clone_from(v);
        }
        if let Some(v) = &self.caption {
            scene.caption.clone_from(v);
        }
        if let Some(v) = &self.fill {
            scene.fill = v.to_ascii_uppercase();
        }
        if let Some(v) = self.x {
            scene.x = v;
        }
        if let Some(v) = self.y {
            scene.y = v;
        }
        if let Some(v) = self.caption_y {
            scene.caption_y = v;
        }
        if let Some(v) = self.behind {
            scene.behind = v;
        }
        if let Some(v) = self.entrance {
            scene.entrance = v;
        }
        if let Some(v) = self.delay_ms {
            scene.delay_ms = v;
        }
        if let Some(at) = self.punch_in_source_flicks {
            scene.punch_in_source_flicks = (at >= 0).then_some(at);
        }
        scene.validate()
    }
}
