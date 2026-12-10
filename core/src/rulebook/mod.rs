//! Versioned creator preferences. Hosts supply their Application Support directory.
//! The store never runs AI or changes a project's cut list by itself.
mod storage;
pub use storage::{LoadedRulebook, RulebookStore};

use crate::{
    rules::Rules,
    time::{FLICKS_PER_SECOND as FPS, Time},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_ID: &str = "default";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum Tightness {
    Tight,
    Normal,
    Relaxed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct KeepWord {
    pub word: String,
    pub only_at_sentence_start: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct Rulebook {
    pub id: String,
    pub name: String,
    pub schema_version: u32,
    pub tightness: Tightness,
    /// None follows the selected tightness preset. Explicit values are flicks.
    pub pause_threshold_flicks: Option<i64>,
    pub filler_words: Vec<String>,
    pub keep_words: Vec<KeepWord>,
    pub ai_rules: String,
    pub target_length_flicks: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RulebookError {
    #[error("This rulebook contains an invalid setting. The previous settings are unchanged.")]
    Invalid,
    #[error("This rulebook needs a newer Ugli version. Its file has not been changed.")]
    NewerVersion,
    #[error("The rulebook location couldn't be read or saved. Existing files are preserved.")]
    Storage,
}

impl Default for Rulebook {
    fn default() -> Self {
        Self {
            id: DEFAULT_ID.into(),
            name: "Default".into(),
            schema_version: SCHEMA_VERSION,
            tightness: Tightness::Normal,
            pause_threshold_flicks: Some(FPS / 2),
            filler_words: ["um", "uh", "erm", "er", "ah", "hmm"]
                .map(str::to_owned)
                .into(),
            keep_words: vec![],
            ai_rules: String::new(),
            target_length_flicks: None,
        }
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    id == DEFAULT_ID || uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}

fn normalize_word(word: &str) -> Result<String, RulebookError> {
    let word = word.trim();
    // Rules operate on individual timed words; silently joining phrases would
    // claim to support phrase matching when the transcript model cannot do so.
    if word.len() > 256 || word.chars().any(char::is_whitespace) {
        return Err(RulebookError::Invalid);
    }
    let normalized: String = word
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect();
    if normalized.is_empty() {
        Err(RulebookError::Invalid)
    } else {
        Ok(normalized)
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn rulebook_word(input: &str) -> Option<String> {
    normalize_word(input).ok()
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn parse_pause_seconds(input: &str) -> Option<i64> {
    let seconds: f64 = input.trim().parse().ok()?;
    if !(0.0..=3600.).contains(&seconds) {
        return None;
    }
    let ticks = (seconds * FPS as f64).round() as i64;
    (ticks > 0).then_some(ticks)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn preset_pause_flicks(tightness: Tightness) -> i64 {
    FPS * match tightness {
        Tightness::Tight => 500,
        Tightness::Normal => 800,
        Tightness::Relaxed => 1200,
    } / 1000
}

impl Rulebook {
    /// Validate and normalize before either persisting or using these preferences.
    pub fn normalized(&self) -> Result<Self, RulebookError> {
        if self.schema_version > SCHEMA_VERSION {
            return Err(RulebookError::NewerVersion);
        }
        if self.schema_version != SCHEMA_VERSION
            || !valid_id(&self.id)
            || self.name.trim().is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
            || self.ai_rules.len() > 32_768
            || self.pause_threshold_flicks.is_some_and(|v| v <= 0)
            || self.target_length_flicks.is_some_and(|v| v <= 0)
            || self.filler_words.len() > 512
            || self.keep_words.len() > 512
        {
            return Err(RulebookError::Invalid);
        }
        let mut result = self.clone();
        result.name = result.name.trim().into();
        result.filler_words = self
            .filler_words
            .iter()
            .map(|w| normalize_word(w))
            .collect::<Result<_, _>>()?;
        // Preserve creator order while deduplicating. Keep Anywhere dominates
        // Start of sentence for the same word, independent of input order.
        let mut seen = std::collections::BTreeSet::new();
        result.filler_words.retain(|w| seen.insert(w.clone()));
        let mut keeps = BTreeMap::<String, bool>::new();
        let mut order = vec![];
        for keep in &self.keep_words {
            let word = normalize_word(&keep.word)?;
            if !keeps.contains_key(&word) {
                order.push(word.clone());
            }
            keeps
                .entry(word)
                .and_modify(|only_start| *only_start &= keep.only_at_sentence_start)
                .or_insert(keep.only_at_sentence_start);
        }
        result.keep_words = order
            .into_iter()
            .map(|word| KeepWord {
                only_at_sentence_start: keeps[&word],
                word,
            })
            .collect();
        Ok(result)
    }

    pub fn rules(&self) -> Result<Rules, RulebookError> {
        let book = self.normalized()?;
        let (pause_left, safety, minimum) = match book.tightness {
            Tightness::Tight => (150, 50, 100),
            Tightness::Normal => (250, 100, 150),
            Tightness::Relaxed => (400, 150, 200),
        };
        Ok(Rules {
            pause_threshold: Time(
                book.pause_threshold_flicks
                    .unwrap_or_else(|| preset_pause_flicks(book.tightness)),
            ),
            pause_left: Time(FPS * pause_left / 1000),
            safety_gap: Time(FPS * safety / 1000),
            minimum_cut: Time(FPS * minimum / 1000),
            fillers: book.filler_words,
            keep: book
                .keep_words
                .into_iter()
                .map(|w| (w.word, w.only_at_sentence_start))
                .collect(),
        })
    }
}
