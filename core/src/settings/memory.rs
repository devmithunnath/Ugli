//! Local opt-in edit-learning & persistent creator style memory (AGT-08 + Phase 2 Batch 7).
//! Unified with Editing DNA v2 `StructuredPreferences` while keeping 100% v1 wire compatibility.
pub use crate::memory::StructuredPreferences;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
use uuid::Uuid;

pub const MAX_FEEDBACK_SIGNALS: usize = 200;
pub const MAX_LEARNED_RULES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSignalKind {
    CutUndone,
    CutAccepted,
    ZoomAdjusted,
    LayoutChanged,
    CaptionStyled,
    AudioAdjusted,
    ColorGraded,
    GraphicAdjusted,
    General,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditFeedbackSignal {
    pub id: String,
    pub kind: FeedbackSignalKind,
    pub pattern_key: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferences: Option<StructuredPreferences>,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedPreferenceSuggestion {
    pub id: String,
    pub pattern_key: String,
    pub proposed_rule: String,
    pub evidence_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example_time_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferences: Option<StructuredPreferences>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedStyleRule {
    pub id: String,
    pub rule_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferences: Option<StructuredPreferences>,
    pub accepted_at: DateTime<Utc>,
}

/// Strictly local, explicit opt-in creator style memory store.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleMemoryStore {
    /// Explicit creator opt-in (defaults to false; no signals recorded while disabled).
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<EditFeedbackSignal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<LearnedPreferenceSuggestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted_rules: Vec<LearnedStyleRule>,
}

impl StyleMemoryStore {
    pub fn load(path: &Path) -> io::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, path)
    }

    /// Record a local edit feedback signal if opt-in learning is enabled.
    /// Automatically synthesizes a reviewable preference suggestion once a pattern repeats >= 2 times.
    pub fn record_signal(
        &mut self,
        kind: FeedbackSignalKind,
        pattern_key: impl Into<String>,
        summary: impl Into<String>,
        source_id: Option<String>,
        time_ms: Option<i64>,
    ) -> bool {
        self.record_signal_with_preferences(kind, pattern_key, summary, source_id, time_ms, None)
    }

    /// Record a local edit feedback signal with optional typed creator preferences.
    pub fn record_signal_with_preferences(
        &mut self,
        kind: FeedbackSignalKind,
        pattern_key: impl Into<String>,
        summary: impl Into<String>,
        source_id: Option<String>,
        time_ms: Option<i64>,
        preferences: Option<StructuredPreferences>,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        let pattern_key = pattern_key.into();
        let summary = summary.into();
        let prefs = preferences.filter(|p| !p.is_empty());
        self.signals.push(EditFeedbackSignal {
            id: format!("sig-{}", Uuid::now_v7()),
            kind,
            pattern_key: pattern_key.clone(),
            summary: summary.clone(),
            source_id,
            time_ms,
            preferences: prefs.clone(),
            recorded_at: Utc::now(),
        });
        if self.signals.len() > MAX_FEEDBACK_SIGNALS {
            let excess = self.signals.len() - MAX_FEEDBACK_SIGNALS;
            self.signals.drain(..excess);
        }

        let count = self
            .signals
            .iter()
            .filter(|s| s.pattern_key == pattern_key)
            .count();
        if count >= 2
            && !self
                .accepted_rules
                .iter()
                .any(|r| r.rule_text.eq_ignore_ascii_case(&summary))
        {
            if let Some(existing) = self
                .suggestions
                .iter_mut()
                .find(|s| s.pattern_key == pattern_key)
            {
                existing.evidence_count = count;
                if existing.example_time_ms.is_none() {
                    existing.example_time_ms = time_ms;
                }
                if let Some(ref p) = prefs {
                    let target = existing.preferences.get_or_insert_with(Default::default);
                    target.merge_from(p);
                }
            } else {
                self.suggestions.push(LearnedPreferenceSuggestion {
                    id: format!("sug-{}", Uuid::now_v7()),
                    pattern_key,
                    proposed_rule: summary,
                    evidence_count: count,
                    example_time_ms: time_ms,
                    preferences: prefs,
                });
            }
        }
        true
    }

    /// Promote a suggested preference into an active accepted creator style rule.
    pub fn accept_suggestion(&mut self, suggestion_id: &str) -> Option<LearnedStyleRule> {
        let pos = self
            .suggestions
            .iter()
            .position(|s| s.id == suggestion_id)?;
        let sug = self.suggestions.remove(pos);
        if self.accepted_rules.len() >= MAX_LEARNED_RULES {
            self.accepted_rules.remove(0);
        }
        let rule = LearnedStyleRule {
            id: format!("rule-{}", Uuid::now_v7()),
            rule_text: sug.proposed_rule,
            preferences: sug.preferences,
            accepted_at: Utc::now(),
        };
        self.accepted_rules.push(rule.clone());
        Some(rule)
    }

    /// Consolidate all accepted rules' structured preferences (newer rules win on conflict).
    pub fn merged_active_preferences(&self) -> StructuredPreferences {
        let mut merged = StructuredPreferences::default();
        for rule in &self.accepted_rules {
            if let Some(ref prefs) = rule.preferences {
                merged.merge_from(prefs);
            }
        }
        merged
    }

    /// Clear all stored edit signals, suggestions, and accepted rules cleanly.
    pub fn clear_all(&mut self) {
        self.signals.clear();
        self.suggestions.clear();
        self.accepted_rules.clear();
    }

    pub fn active_rule_texts(&self) -> Vec<String> {
        self.accepted_rules
            .iter()
            .map(|r| r.rule_text.clone())
            .collect()
    }
}
