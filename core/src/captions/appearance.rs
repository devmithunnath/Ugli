//! Sparse, source-word anchored visual edits. Text and translation records stay independent.
use super::{Captions, cues};
use crate::project::Document;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct Position {
    pub x: f64,
    pub y: f64,
}
impl Position {
    fn valid(self) -> bool {
        (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Appearance {
    pub preset: String,
    pub font: String,
    pub weight: u16,
    pub size: u16,
    pub color: String,
    pub background: String,
    pub position: Position,
    pub highlight: bool,
    pub highlight_color: String,
    pub avoid_bubble: bool,
}
impl Appearance {
    pub fn valid(&self) -> bool {
        let rgb = |s: &str| {
            s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
        };
        let valid_weight = (100..=900).contains(&self.weight) && self.weight.is_multiple_of(100);
        matches!(self.preset.as_str(), "clean" | "bold" | "boxed" | "custom")
            && crate::typography::is_allowed_caption_font(&self.font)
            && valid_weight
            && (24..=160).contains(&self.size)
            && matches!(
                self.background.as_str(),
                "outline" | "shadow" | "box" | "none"
            )
            && rgb(&self.color)
            && rgb(&self.highlight_color)
            && self.position.valid()
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Emphasis {
    pub text: String,
    pub indices: BTreeSet<usize>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visuals {
    pub style: Option<Appearance>,
    pub positions: BTreeMap<String, Position>,
    /// Cue ID → language → exact visible text and whitespace-delimited word occurrences.
    pub emphasis: BTreeMap<String, BTreeMap<String, Emphasis>>,
}
impl Visuals {
    pub fn is_empty(&self) -> bool {
        self.style.is_none() && self.positions.is_empty() && self.emphasis.is_empty()
    }
    pub fn valid(&self) -> bool {
        self.style.as_ref().is_none_or(Appearance::valid)
            && self.positions.values().all(|p| p.valid())
            && self.emphasis.values().flatten().all(|(_, m)| {
                let count = m.text.split_whitespace().count();
                super::edit::clean_text(&m.text) && m.indices.iter().all(|i| *i < count)
            })
    }
}
#[derive(Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VisualEdit {
    Project {
        style: Appearance,
        keep_positions: bool,
    },
    Position {
        id: String,
        value: Option<Position>,
    },
    Emphasis {
        id: String,
        language: String,
        text: String,
        index: usize,
        enabled: bool,
    },
}
impl VisualEdit {
    pub fn apply(self, d: &Document, p: &mut Captions) -> Result<&'static str, &'static str> {
        match self {
            Self::Project {
                style,
                keep_positions,
            } => {
                if !style.valid() {
                    return Err("Invalid caption style.");
                }
                p.visuals.style = Some(style);
                if !keep_positions {
                    let active: BTreeSet<_> = cues(d)
                        .into_iter()
                        .filter(|c| !c.removed)
                        .map(|c| c.id)
                        .collect();
                    p.visuals.positions.retain(|id, _| !active.contains(id));
                }
                Ok("Apply project caption style")
            }
            Self::Position { id, value } => {
                if !cues(d).iter().any(|c| c.id == id && !c.removed) {
                    return Err("Select an active caption.");
                }
                match value {
                    Some(pos) if pos.valid() => {
                        p.visuals.positions.insert(id, pos);
                    }
                    None => {
                        p.visuals.positions.remove(&id);
                    }
                    _ => return Err("Invalid caption position."),
                }
                Ok("Change caption position")
            }
            Self::Emphasis {
                id,
                language,
                text,
                index,
                enabled,
            } => {
                let c = cues(d)
                    .into_iter()
                    .find(|c| c.id == id && !c.removed)
                    .ok_or("Select an active caption.")?;
                let current = if language == p.language {
                    c.lines.join("\n")
                } else {
                    p.translations
                        .get(&language)
                        .and_then(|t| t.get(&id))
                        .ok_or("Unknown translation.")?
                        .text
                        .clone()
                };
                if text != current || index >= text.split_whitespace().count() {
                    return Err("The caption wording changed.");
                }
                let langs = p.visuals.emphasis.entry(id.clone()).or_default();
                let mark = langs.entry(language.clone()).or_insert_with(|| Emphasis {
                    text: text.clone(),
                    indices: Default::default(),
                });
                if mark.text != text {
                    mark.text = text;
                    mark.indices.clear();
                }
                if enabled {
                    mark.indices.insert(index);
                } else {
                    mark.indices.remove(&index);
                }
                if mark.indices.is_empty() {
                    langs.remove(&language);
                }
                if langs.is_empty() {
                    p.visuals.emphasis.remove(&id);
                }
                Ok("Emphasize caption word")
            }
        }
    }
}
