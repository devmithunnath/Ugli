//! Confidence scoring, recency decay, anti-overfitting promotion, contradiction superseding,
//! playbook mutations, and lossless v1 `StyleMemoryStore` migration.
use super::model::{
    EditingDnaError, GLOBAL_DEFAULT_PLAYBOOK_ID, GlobalEditingDna, LearnedRule,
    MAX_CUSTOM_PLAYBOOKS, MAX_LEARNED_RULES_V2, MAX_NOTE_LEN, MAX_OBSERVED_SIGNALS, ObservedSignal,
    RuleOrigin, RuleStatus, StructuredPreferences, StylePlaybook, is_builtin_playbook_id,
    sanitize_text,
};
use crate::settings::memory::{FeedbackSignalKind, StyleMemoryStore};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const RECENCY_GRACE_DAYS: f64 = 90.0;
pub const RECENCY_HALF_LIFE_DAYS: f64 = 90.0;
pub const AUTO_PROMOTE_MIN_CONFIDENCE: f32 = 0.90;
pub const AUTO_PROMOTE_MIN_PROJECTS: usize = 3;
pub const PROMOTE_MIN_DISTINCT_PROJECTS: usize = 2;
pub const PROMOTE_MIN_SAME_CONTEXT_COUNT: usize = 3;
pub const SNOOZE_COOLDOWN_DAYS: i64 = 14;
pub const STALE_SUGGESTION_CONFIDENCE_FLOOR: f32 = 0.25;

/// Exponential decay multiplier applied to unreinforced `Observed` signals/rules after 90 days.
/// Returns `1.0` within the 90-day grace window, halving every 90 days thereafter.
pub fn recency_decay_factor(age_days: f64) -> f32 {
    if !age_days.is_finite() || age_days <= RECENCY_GRACE_DAYS {
        1.0
    } else {
        let overdue = age_days - RECENCY_GRACE_DAYS;
        0.5_f64.powf(overdue / RECENCY_HALF_LIFE_DAYS) as f32
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecayReport {
    pub rules_decayed: usize,
    pub stale_suggestions_removed: usize,
}

/// Apply gentle 90+ day recency decay to unreinforced `Observed` rules (never decaying `Pinned` rules).
pub fn apply_recency_decay(dna: &mut GlobalEditingDna, now: DateTime<Utc>) -> DecayReport {
    let mut report = DecayReport::default();
    let mut remove_ids = Vec::new();

    for rule in &mut dna.rules {
        if rule.origin != RuleOrigin::Observed
            || !matches!(
                rule.status,
                RuleStatus::Active | RuleStatus::PendingSuggestion
            )
        {
            continue;
        }
        let age_days = (now - rule.last_observed_at).num_seconds() as f64 / 86_400.0;
        if age_days > RECENCY_GRACE_DAYS {
            let factor = recency_decay_factor(age_days);
            let next_conf = (rule.confidence * factor).clamp(0.0, 1.0);
            if (next_conf - rule.confidence).abs() > 1e-4 {
                rule.confidence = next_conf;
                report.rules_decayed += 1;
            }
            if rule.status == RuleStatus::PendingSuggestion
                && rule.confidence < STALE_SUGGESTION_CONFIDENCE_FLOOR
            {
                remove_ids.push(rule.id.clone());
            }
        }
    }

    if !remove_ids.is_empty() {
        dna.rules.retain(|r| !remove_ids.contains(&r.id));
        report.stale_suggestions_removed = remove_ids.len();
    }

    if report.rules_decayed > 0 || report.stale_suggestions_removed > 0 {
        dna.updated_at = now;
    }
    report
}

/// Input payload for recording a local editing observation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationInput {
    pub kind: FeedbackSignalKind,
    #[serde(default = "default_global_scope")]
    pub scope_playbook_id: String,
    pub preference_key: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    /// Export-shipped observations carry weight `3.0`; mid-edit tweaks carry `1.0`.
    #[serde(default = "default_weight")]
    pub weight: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numeric_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categorical_value: Option<String>,
    #[serde(default)]
    pub preferences: StructuredPreferences,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
}

fn default_global_scope() -> String {
    GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()
}

fn default_weight() -> f32 {
    1.0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationOutcome {
    pub recorded: bool,
    pub suppressed_by_cooldown: bool,
    pub auto_promoted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_rule: Option<LearnedRule>,
}

fn numeric_variance_tolerance(preference_key: &str, mean: f64) -> f64 {
    let key = preference_key.to_ascii_lowercase();
    if key.contains("gain") || key.contains("duck") || key.contains("lufs") {
        2.5
    } else if key.contains("scale") || key.contains("intensity") {
        0.18
    } else if key.contains("ms") {
        150.0
    } else if key.contains("words") {
        0.5
    } else {
        (mean.abs() * 0.15).max(1.0)
    }
}

fn evaluate_consistency(signals: &[(&ObservedSignal, f64)], preference_key: &str) -> (bool, f64) {
    if signals.is_empty() {
        return (false, 0.0);
    }

    // Numeric consistency check: require low weighted standard deviation.
    let numeric_samples: Vec<(f64, f64)> = signals
        .iter()
        .filter_map(|(s, w)| s.numeric_value.filter(|v| v.is_finite()).map(|v| (v, *w)))
        .collect();
    if numeric_samples.len() >= 2 {
        let total_w: f64 = numeric_samples.iter().map(|(_, w)| *w).sum();
        if total_w <= 0.0 {
            return (false, 0.0);
        }
        let mean = numeric_samples.iter().map(|(v, w)| v * w).sum::<f64>() / total_w;
        let variance = numeric_samples
            .iter()
            .map(|(v, w)| w * (v - mean).powi(2))
            .sum::<f64>()
            / total_w;
        let std_dev = variance.sqrt();
        let tol = numeric_variance_tolerance(preference_key, mean);
        if std_dev > tol {
            return (false, (1.0 - (std_dev / (tol * 2.0))).clamp(0.0, 1.0));
        }
        let consistency = (1.0 - (std_dev / (tol * 2.5))).clamp(0.75, 1.0);
        return (true, consistency);
    }

    // Categorical consistency check: modal value must represent >= 75% of decayed weight.
    let cat_samples: Vec<(&str, f64)> = signals
        .iter()
        .filter_map(|(s, w)| s.categorical_value.as_deref().map(|c| (c, *w)))
        .collect();
    if cat_samples.len() >= 2 {
        let total_w: f64 = cat_samples.iter().map(|(_, w)| *w).sum();
        if total_w <= 0.0 {
            return (false, 0.0);
        }
        let mut counts = std::collections::BTreeMap::<String, f64>::new();
        for (c, w) in cat_samples {
            *counts.entry(c.trim().to_ascii_lowercase()).or_default() += w;
        }
        let best_w = counts.values().copied().fold(0.0_f64, f64::max);
        let ratio = best_w / total_w;
        return (ratio >= 0.75, ratio);
    }

    (true, 1.0)
}

fn compute_observed_confidence(
    weighted_sum: f64,
    distinct_projects: usize,
    consistency: f64,
    latest_decay: f64,
) -> f32 {
    let base = 1.0 - (-weighted_sum / 4.5).exp();
    let project_bonus = 0.08 * (distinct_projects.min(4) as f64);
    ((base + project_bonus) * consistency * latest_decay).clamp(0.05, 0.98) as f32
}

fn is_suppressed_by_dismissal(
    dna: &GlobalEditingDna,
    scope_playbook_id: &str,
    preference_key: &str,
    now: DateTime<Utc>,
) -> bool {
    dna.rules.iter().any(|r| {
        r.status == RuleStatus::Dismissed
            && r.scope_playbook_id == scope_playbook_id
            && r.preference_key == preference_key
            && (r.dismissed_never_ask || r.dismissed_until.is_some_and(|until| until > now))
    })
}

/// Deterministically mark older conflicting Active or PendingSuggestion rules in the same scope
/// as `Superseded` (preserving full audit trail).
pub fn supersede_conflicting_rules(
    dna: &mut GlobalEditingDna,
    scope_playbook_id: &str,
    preference_key: &str,
    new_preferences: &StructuredPreferences,
    superseding_id: &str,
) -> usize {
    let mut count = 0;
    for rule in &mut dna.rules {
        if rule.id == superseding_id || rule.scope_playbook_id != scope_playbook_id {
            continue;
        }
        if !matches!(
            rule.status,
            RuleStatus::Active | RuleStatus::PendingSuggestion
        ) {
            continue;
        }
        let same_key = rule.preference_key == preference_key;
        let overlaps_fields = !new_preferences.is_empty()
            && !rule.preferences.is_empty()
            && rule.preferences.overlaps_keys(new_preferences);
        if same_key || overlaps_fields {
            rule.status = RuleStatus::Superseded;
            rule.superseded_by = Some(superseding_id.to_string());
            count += 1;
        }
    }
    count
}

fn enforce_rule_cap(dna: &mut GlobalEditingDna) {
    while dna.rules.len() > MAX_LEARNED_RULES_V2 {
        // Evict oldest Superseded/Dismissed audit entries first, never evicting Active/Pinned rules prematurely.
        if let Some(idx) = dna
            .rules
            .iter()
            .position(|r| matches!(r.status, RuleStatus::Superseded | RuleStatus::Dismissed))
        {
            dna.rules.remove(idx);
        } else {
            dna.rules.remove(0);
        }
    }
}

/// Record a weighted observation and evaluate anti-overfitting promotion thresholds.
pub fn record_observation(
    dna: &mut GlobalEditingDna,
    input: ObservationInput,
) -> Result<ObservationOutcome, EditingDnaError> {
    if !dna.learning_enabled {
        return Ok(ObservationOutcome::default());
    }

    let now = input.observed_at.unwrap_or_else(Utc::now);
    let scope_id = if dna.playbook(&input.scope_playbook_id).is_some() {
        input.scope_playbook_id.clone()
    } else {
        GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()
    };
    let preference_key = sanitize_text("preferenceKey", &input.preference_key, 96)?;
    if preference_key.is_empty() {
        return Err(EditingDnaError::invalid(
            "preferenceKey",
            "must be non-empty",
        ));
    }
    let summary = sanitize_text("summary", &input.summary, MAX_NOTE_LEN)?;
    if summary.is_empty() {
        return Err(EditingDnaError::invalid("summary", "must be non-empty"));
    }
    input.preferences.validate()?;
    let weight = if input.weight.is_finite() && input.weight > 0.0 {
        input.weight.clamp(0.1, 10.0)
    } else {
        1.0
    };

    dna.signals.push(ObservedSignal {
        id: format!("sig-{}", Uuid::now_v7()),
        kind: input.kind,
        scope_playbook_id: scope_id.clone(),
        preference_key: preference_key.clone(),
        summary: summary.clone(),
        project_id: input.project_id,
        weight,
        numeric_value: input.numeric_value,
        categorical_value: input.categorical_value.clone(),
        preferences: input.preferences.clone(),
        observed_at: now,
    });
    if dna.signals.len() > MAX_OBSERVED_SIGNALS {
        let excess = dna.signals.len() - MAX_OBSERVED_SIGNALS;
        dna.signals.drain(..excess);
    }
    dna.updated_at = now;

    // Never re-prompt dismissed/snoozed rules.
    if is_suppressed_by_dismissal(dna, &scope_id, &preference_key, now) {
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: true,
            auto_promoted: false,
            promoted_rule: None,
        });
    }

    // Gather matching signals for `(scope_id, preference_key)` with recency decay weights.
    let matching: Vec<(&ObservedSignal, f64)> = dna
        .signals
        .iter()
        .filter(|s| s.scope_playbook_id == scope_id && s.preference_key == preference_key)
        .map(|s| {
            let age_days = (now - s.observed_at).num_seconds().max(0) as f64 / 86_400.0;
            let decayed_w = f64::from(s.weight) * f64::from(recency_decay_factor(age_days));
            (s, decayed_w)
        })
        .filter(|(_, w)| *w > 0.05)
        .collect();

    let mut distinct_projects: Vec<Uuid> = Vec::new();
    for (sig, _) in &matching {
        if let Some(pid) = sig.project_id
            && !distinct_projects.contains(&pid)
        {
            distinct_projects.push(pid);
        }
    }

    // Anti-overfitting threshold: NEVER promote after 1 single video (<3 overrides).
    let meets_count_gate = distinct_projects.len() >= PROMOTE_MIN_DISTINCT_PROJECTS
        || matching.len() >= PROMOTE_MIN_SAME_CONTEXT_COUNT;
    if !meets_count_gate {
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: false,
            auto_promoted: false,
            promoted_rule: None,
        });
    }

    let (is_consistent, consistency) = evaluate_consistency(&matching, &preference_key);
    if !is_consistent {
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: false,
            auto_promoted: false,
            promoted_rule: None,
        });
    }

    let weighted_sum: f64 = matching.iter().map(|(_, w)| *w).sum();
    let confidence =
        compute_observed_confidence(weighted_sum, distinct_projects.len(), consistency, 1.0);
    let evidence_count = matching.len() as u32;

    // Merge the latest consistent preferences across matching signals.
    let mut merged_prefs = StructuredPreferences::default();
    for (sig, _) in &matching {
        merged_prefs.merge_from(&sig.preferences);
    }

    // If an identical Active rule already exists in this scope, refresh its evidence/confidence cleanly.
    if let Some(active) = dna.rules.iter_mut().find(|r| {
        r.status == RuleStatus::Active
            && r.scope_playbook_id == scope_id
            && r.preference_key == preference_key
            && r.preferences == merged_prefs
    }) {
        active.evidence_count = active.evidence_count.max(evidence_count);
        for pid in &distinct_projects {
            if !active.distinct_project_ids.contains(pid) {
                active.distinct_project_ids.push(*pid);
            }
        }
        active.last_observed_at = now;
        if active.origin != RuleOrigin::Pinned {
            active.confidence = active.confidence.max(confidence);
        }
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: false,
            auto_promoted: false,
            promoted_rule: None,
        });
    }

    let should_auto_promote = dna.auto_promote_high_confidence
        && confidence >= AUTO_PROMOTE_MIN_CONFIDENCE
        && distinct_projects.len() >= AUTO_PROMOTE_MIN_PROJECTS;

    if should_auto_promote {
        let new_id = format!("rule-{}", Uuid::now_v7());
        supersede_conflicting_rules(dna, &scope_id, &preference_key, &merged_prefs, &new_id);
        let rule = LearnedRule {
            id: new_id,
            scope_playbook_id: scope_id,
            preference_key,
            summary,
            preferences: merged_prefs,
            origin: RuleOrigin::Observed,
            confidence,
            evidence_count,
            distinct_project_ids: distinct_projects,
            last_observed_at: now,
            created_at: now,
            status: RuleStatus::Active,
            superseded_by: None,
            dismissed_never_ask: false,
            dismissed_until: None,
        };
        dna.rules.push(rule.clone());
        enforce_rule_cap(dna);
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: false,
            auto_promoted: true,
            promoted_rule: Some(rule),
        });
    }

    // Upsert `PendingSuggestion` for explicit creator review.
    if let Some(existing) = dna.rules.iter_mut().find(|r| {
        r.status == RuleStatus::PendingSuggestion
            && r.scope_playbook_id == scope_id
            && r.preference_key == preference_key
    }) {
        existing.summary = summary;
        existing.preferences = merged_prefs;
        existing.confidence = confidence;
        existing.evidence_count = evidence_count;
        existing.distinct_project_ids = distinct_projects;
        existing.last_observed_at = now;
        let updated = existing.clone();
        return Ok(ObservationOutcome {
            recorded: true,
            suppressed_by_cooldown: false,
            auto_promoted: false,
            promoted_rule: Some(updated),
        });
    }

    let rule = LearnedRule {
        id: format!("rule-{}", Uuid::now_v7()),
        scope_playbook_id: scope_id,
        preference_key,
        summary,
        preferences: merged_prefs,
        origin: RuleOrigin::Observed,
        confidence,
        evidence_count,
        distinct_project_ids: distinct_projects,
        last_observed_at: now,
        created_at: now,
        status: RuleStatus::PendingSuggestion,
        superseded_by: None,
        dismissed_never_ask: false,
        dismissed_until: None,
    };
    dna.rules.push(rule.clone());
    enforce_rule_cap(dna);
    Ok(ObservationOutcome {
        recorded: true,
        suppressed_by_cooldown: false,
        auto_promoted: false,
        promoted_rule: Some(rule),
    })
}

/// Pin an explicit creator rule (`origin = Pinned`, `confidence = 1.0`, `status = Active`),
/// deterministically superseding any conflicting rule in the same scope.
pub fn pin_rule(
    dna: &mut GlobalEditingDna,
    scope_playbook_id: &str,
    preference_key: &str,
    summary: &str,
    preferences: StructuredPreferences,
) -> Result<LearnedRule, EditingDnaError> {
    if dna.playbook(scope_playbook_id).is_none() {
        return Err(EditingDnaError::not_found(format!(
            "Playbook `{scope_playbook_id}` not found"
        )));
    }
    let key = sanitize_text("preferenceKey", preference_key, 96)?;
    if key.is_empty() {
        return Err(EditingDnaError::invalid(
            "preferenceKey",
            "must be non-empty",
        ));
    }
    let clean_summary = sanitize_text("summary", summary, MAX_NOTE_LEN)?;
    if clean_summary.is_empty() {
        return Err(EditingDnaError::invalid("summary", "must be non-empty"));
    }
    preferences.validate()?;

    let now = Utc::now();
    let new_id = format!("rule-{}", Uuid::now_v7());
    supersede_conflicting_rules(dna, scope_playbook_id, &key, &preferences, &new_id);

    let rule = LearnedRule {
        id: new_id,
        scope_playbook_id: scope_playbook_id.to_string(),
        preference_key: key,
        summary: clean_summary,
        preferences,
        origin: RuleOrigin::Pinned,
        confidence: 1.0,
        evidence_count: 1,
        distinct_project_ids: Vec::new(),
        last_observed_at: now,
        created_at: now,
        status: RuleStatus::Active,
        superseded_by: None,
        dismissed_never_ask: false,
        dismissed_until: None,
    };
    dna.rules.push(rule.clone());
    dna.updated_at = now;
    enforce_rule_cap(dna);
    Ok(rule)
}

/// Accept a `PendingSuggestion` into `Active` status, superseding any conflicting rule in the same scope.
pub fn accept_rule(
    dna: &mut GlobalEditingDna,
    rule_id: &str,
) -> Result<LearnedRule, EditingDnaError> {
    let idx = dna
        .rules
        .iter()
        .position(|r| r.id == rule_id)
        .ok_or_else(|| EditingDnaError::not_found(format!("Rule `{rule_id}` not found")))?;

    let scope = dna.rules[idx].scope_playbook_id.clone();
    let key = dna.rules[idx].preference_key.clone();
    let prefs = dna.rules[idx].preferences.clone();
    let id = dna.rules[idx].id.clone();

    supersede_conflicting_rules(dna, &scope, &key, &prefs, &id);

    let now = Utc::now();
    let rule = dna
        .rules
        .iter_mut()
        .find(|r| r.id == id)
        .expect("rule present");
    rule.status = RuleStatus::Active;
    rule.superseded_by = None;
    rule.dismissed_never_ask = false;
    rule.dismissed_until = None;
    rule.last_observed_at = now;
    let out = rule.clone();
    dna.updated_at = now;
    Ok(out)
}

/// Dismiss a `PendingSuggestion` ("Not now" = 14-day snooze; "Never ask" = permanent cooldown).
pub fn dismiss_rule(
    dna: &mut GlobalEditingDna,
    rule_id: &str,
    never_ask: bool,
    now: DateTime<Utc>,
) -> Result<LearnedRule, EditingDnaError> {
    let rule = dna
        .rules
        .iter_mut()
        .find(|r| r.id == rule_id)
        .ok_or_else(|| EditingDnaError::not_found(format!("Rule `{rule_id}` not found")))?;

    rule.status = RuleStatus::Dismissed;
    rule.dismissed_never_ask = never_ask;
    rule.dismissed_until = if never_ask {
        None
    } else {
        Some(now + Duration::days(SNOOZE_COOLDOWN_DAYS))
    };
    let out = rule.clone();
    dna.updated_at = now;
    Ok(out)
}

/// Permanently remove a rule from memory (cleanly reverting its resolved effect).
pub fn remove_rule(dna: &mut GlobalEditingDna, rule_id: &str) -> Result<(), EditingDnaError> {
    let before = dna.rules.len();
    dna.rules.retain(|r| r.id != rule_id);
    if dna.rules.len() == before {
        return Err(EditingDnaError::not_found(format!(
            "Rule `{rule_id}` not found"
        )));
    }
    dna.updated_at = Utc::now();
    Ok(())
}

/// Switch an existing rule's scope (e.g., from `reels_9x16` to `global_default`) and supersede
/// any conflicting active rule in the destination scope.
pub fn switch_rule_scope(
    dna: &mut GlobalEditingDna,
    rule_id: &str,
    new_scope_playbook_id: &str,
) -> Result<LearnedRule, EditingDnaError> {
    if dna.playbook(new_scope_playbook_id).is_none() {
        return Err(EditingDnaError::not_found(format!(
            "Playbook `{new_scope_playbook_id}` not found"
        )));
    }
    let idx = dna
        .rules
        .iter()
        .position(|r| r.id == rule_id)
        .ok_or_else(|| EditingDnaError::not_found(format!("Rule `{rule_id}` not found")))?;

    let is_active = dna.rules[idx].status == RuleStatus::Active;
    let key = dna.rules[idx].preference_key.clone();
    let prefs = dna.rules[idx].preferences.clone();
    let id = dna.rules[idx].id.clone();

    if is_active {
        supersede_conflicting_rules(dna, new_scope_playbook_id, &key, &prefs, &id);
    }

    let now = Utc::now();
    let rule = dna
        .rules
        .iter_mut()
        .find(|r| r.id == id)
        .expect("rule present");
    rule.scope_playbook_id = new_scope_playbook_id.to_string();
    rule.last_observed_at = now;
    let out = rule.clone();
    dna.updated_at = now;
    Ok(out)
}

/// Create or update a `StylePlaybook`. When direct playbook preferences are updated, any older
/// conflicting active rule in that same playbook is deterministically superseded.
pub fn upsert_playbook(
    dna: &mut GlobalEditingDna,
    mut playbook: StylePlaybook,
) -> Result<StylePlaybook, EditingDnaError> {
    let now = Utc::now();
    let builtin = is_builtin_playbook_id(&playbook.id);
    playbook.is_builtin = builtin;
    if playbook.id == GLOBAL_DEFAULT_PLAYBOOK_ID {
        playbook.parent_playbook_id = None;
    } else if playbook.parent_playbook_id.is_none() {
        playbook.parent_playbook_id = Some(GLOBAL_DEFAULT_PLAYBOOK_ID.to_string());
    }
    playbook.updated_at = now;
    playbook.validate()?;

    if let Some(ref parent) = playbook.parent_playbook_id
        && dna.playbook(parent).is_none()
    {
        return Err(EditingDnaError::invalid(
            "playbook.parentPlaybookId",
            format!("parent playbook `{parent}` does not exist"),
        ));
    }

    let existing_idx = dna.playbooks.iter().position(|p| p.id == playbook.id);
    if existing_idx.is_none() && !builtin {
        let custom_count = dna.playbooks.iter().filter(|p| !p.is_builtin).count();
        if custom_count >= MAX_CUSTOM_PLAYBOOKS {
            return Err(EditingDnaError::invalid(
                "playbooks",
                format!("maximum of {MAX_CUSTOM_PLAYBOOKS} custom playbooks reached"),
            ));
        }
    }

    // Supersede only active rules whose keys were explicitly added/changed on this playbook.
    if !playbook.preferences.is_empty() {
        let changed = if let Some(idx) = existing_idx {
            playbook
                .preferences
                .changed_fields_from(&dna.playbooks[idx].preferences)
        } else {
            playbook.preferences.clone()
        };
        if !changed.is_empty() {
            let marker = format!("playbook:{}", playbook.id);
            supersede_conflicting_rules(dna, &playbook.id, "", &changed, &marker);
        }
    }

    if let Some(idx) = existing_idx {
        playbook.created_at = dna.playbooks[idx].created_at;
        dna.playbooks[idx] = playbook.clone();
    } else {
        playbook.created_at = now;
        dna.playbooks.push(playbook.clone());
    }
    dna.updated_at = now;
    Ok(playbook)
}

/// Delete a custom user playbook (built-in playbooks cannot be deleted).
pub fn delete_playbook(
    dna: &mut GlobalEditingDna,
    playbook_id: &str,
) -> Result<(), EditingDnaError> {
    if is_builtin_playbook_id(playbook_id) {
        return Err(EditingDnaError::invalid(
            "playbookId",
            "built-in playbooks cannot be deleted",
        ));
    }
    let before = dna.playbooks.len();
    dna.playbooks.retain(|p| p.id != playbook_id);
    if dna.playbooks.len() == before {
        return Err(EditingDnaError::not_found(format!(
            "Playbook `{playbook_id}` not found"
        )));
    }
    // Re-parent any child custom playbooks back to global_default cleanly.
    for pb in &mut dna.playbooks {
        if pb.parent_playbook_id.as_deref() == Some(playbook_id) {
            pb.parent_playbook_id = Some(GLOBAL_DEFAULT_PLAYBOOK_ID.to_string());
        }
    }
    // Remove rules strictly bound to the deleted playbook.
    dna.rules.retain(|r| r.scope_playbook_id != playbook_id);
    dna.updated_at = Utc::now();
    Ok(())
}

/// Losslessly and idempotently migrate a v1 `StyleMemoryStore` into v2 `GlobalEditingDna`.
/// Preserves opt-in flag, all accepted rules (with structured preferences), pending suggestions,
/// and recorded signals without duplicating previously migrated entries.
pub fn migrate_from_v1(
    dna: &mut GlobalEditingDna,
    v1: &StyleMemoryStore,
    project_id: Option<Uuid>,
) -> usize {
    let mut imported = 0;
    if v1.enabled {
        dna.learning_enabled = true;
    }

    for rule in &v1.accepted_rules {
        if dna.rules.iter().any(|r| r.id == rule.id) {
            continue;
        }
        let prefs = rule.preferences.clone().unwrap_or_default();
        let pref_key = prefs
            .set_keys()
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("v1_rule:{}", rule.id));
        supersede_conflicting_rules(dna, GLOBAL_DEFAULT_PLAYBOOK_ID, &pref_key, &prefs, &rule.id);
        dna.rules.push(LearnedRule {
            id: rule.id.clone(),
            scope_playbook_id: GLOBAL_DEFAULT_PLAYBOOK_ID.to_string(),
            preference_key: pref_key,
            summary: rule.rule_text.clone(),
            preferences: prefs,
            origin: RuleOrigin::Pinned,
            confidence: 1.0,
            evidence_count: 1,
            distinct_project_ids: project_id.into_iter().collect(),
            last_observed_at: rule.accepted_at,
            created_at: rule.accepted_at,
            status: RuleStatus::Active,
            superseded_by: None,
            dismissed_never_ask: false,
            dismissed_until: None,
        });
        imported += 1;
    }

    for sug in &v1.suggestions {
        if dna.rules.iter().any(|r| r.id == sug.id) {
            continue;
        }
        let now = Utc::now();
        let prefs = sug.preferences.clone().unwrap_or_default();
        dna.rules.push(LearnedRule {
            id: sug.id.clone(),
            scope_playbook_id: GLOBAL_DEFAULT_PLAYBOOK_ID.to_string(),
            preference_key: sug.pattern_key.clone(),
            summary: sug.proposed_rule.clone(),
            preferences: prefs,
            origin: RuleOrigin::Observed,
            confidence: 0.65,
            evidence_count: sug.evidence_count.max(1) as u32,
            distinct_project_ids: project_id.into_iter().collect(),
            last_observed_at: now,
            created_at: now,
            status: RuleStatus::PendingSuggestion,
            superseded_by: None,
            dismissed_never_ask: false,
            dismissed_until: None,
        });
        imported += 1;
    }

    for sig in &v1.signals {
        if dna.signals.iter().any(|s| s.id == sig.id) {
            continue;
        }
        dna.signals.push(ObservedSignal {
            id: sig.id.clone(),
            kind: sig.kind,
            scope_playbook_id: GLOBAL_DEFAULT_PLAYBOOK_ID.to_string(),
            preference_key: sig.pattern_key.clone(),
            summary: sig.summary.clone(),
            project_id,
            weight: 1.0,
            numeric_value: None,
            categorical_value: None,
            preferences: sig.preferences.clone().unwrap_or_default(),
            observed_at: sig.recorded_at,
        });
        imported += 1;
    }

    if dna.signals.len() > MAX_OBSERVED_SIGNALS {
        let excess = dna.signals.len() - MAX_OBSERVED_SIGNALS;
        dna.signals.drain(..excess);
    }
    enforce_rule_cap(dna);
    if imported > 0 {
        dna.updated_at = Utc::now();
    }
    imported
}
