//! Deterministic context-playbook matching and `Global -> Playbook -> Project Override` resolver.
use super::model::{
    EffectiveEditingStyle, GLOBAL_DEFAULT_PLAYBOOK_ID, GlobalEditingDna, PLAYBOOK_DEMO_16X9_ID,
    PLAYBOOK_REELS_9X16_ID, PLAYBOOK_SCREEN_TUTORIAL_ID, PLAYBOOK_TALKING_HEAD_16X9_ID,
    ProjectStyleContext, ProjectStyleOverride, RuleStatus, SourceModality, StructuredPreferences,
};
use crate::model::project::ProjectCanvas;
use std::collections::{BTreeMap, BTreeSet};

const MAX_INHERITANCE_DEPTH: usize = 8;

/// Deterministically auto-match a built-in context playbook from canvas & source modality.
pub fn match_builtin_playbook(context: &ProjectStyleContext) -> &'static str {
    let is_vertical = context.is_portrait || context.canvas == ProjectCanvas::Vertical9x16;
    if is_vertical {
        return PLAYBOOK_REELS_9X16_ID;
    }

    match context.modality {
        SourceModality::ScreenTutorial => return PLAYBOOK_SCREEN_TUTORIAL_ID,
        SourceModality::CameraAndScreen => return PLAYBOOK_DEMO_16X9_ID,
        SourceModality::ScreenOnly => {
            return if context.has_mouse_telemetry {
                PLAYBOOK_SCREEN_TUTORIAL_ID
            } else {
                PLAYBOOK_DEMO_16X9_ID
            };
        }
        SourceModality::TalkingHead => return PLAYBOOK_TALKING_HEAD_16X9_ID,
        SourceModality::Unknown => {}
    }

    if context.has_screen_capture {
        if context.has_mouse_telemetry && !context.has_camera {
            PLAYBOOK_SCREEN_TUTORIAL_ID
        } else {
            PLAYBOOK_DEMO_16X9_ID
        }
    } else if context.has_camera {
        PLAYBOOK_TALKING_HEAD_16X9_ID
    } else {
        GLOBAL_DEFAULT_PLAYBOOK_ID
    }
}

/// Build the cycle-safe inheritance chain from root (`global_default`) to `leaf_playbook_id`.
pub fn playbook_inheritance_chain(dna: &GlobalEditingDna, leaf_playbook_id: &str) -> Vec<String> {
    let mut reversed = Vec::new();
    let mut visited = BTreeSet::new();
    let mut current = Some(leaf_playbook_id.to_string());

    for _ in 0..MAX_INHERITANCE_DEPTH {
        let Some(id) = current else { break };
        if !visited.insert(id.clone()) {
            break;
        }
        if let Some(pb) = dna.playbook(&id) {
            reversed.push(pb.id.clone());
            current = pb.parent_playbook_id.clone();
        } else {
            break;
        }
    }

    if !visited.contains(GLOBAL_DEFAULT_PLAYBOOK_ID)
        && dna.playbook(GLOBAL_DEFAULT_PLAYBOOK_ID).is_some()
    {
        reversed.push(GLOBAL_DEFAULT_PLAYBOOK_ID.to_string());
    }

    reversed.reverse();
    reversed
}

/// Resolve the single canonical `EffectiveEditingStyle` for a project using deterministic precedence:
/// `Global Default -> Parent Playbook(s) -> Matched Context/Custom Playbook -> Active Rules per scope -> Project Override`.
pub fn resolve_effective_style(
    dna: &GlobalEditingDna,
    context: &ProjectStyleContext,
    project_override: Option<&ProjectStyleOverride>,
) -> EffectiveEditingStyle {
    let explicit_id = project_override
        .and_then(|ov| ov.playbook_id.as_deref())
        .filter(|id| dna.playbook(id).is_some());

    // Resolve Creative Style Pack (`CRE-10`, e.g. `playbook_id: "style_tech_creator"` or `extra["stylePackId"]`)
    // even when not persisted inside the 5 baseline `dna.playbooks` entries.
    let resolved_style_pack = if explicit_id.is_none() {
        project_override
            .and_then(|ov| {
                ov.preferences
                    .extra
                    .get("stylePackId")
                    .and_then(serde_json::Value::as_str)
                    .or(ov.playbook_id.as_deref())
            })
            .and_then(|raw| crate::catalog::style_packs::resolve_style_pack(raw, None))
    } else {
        None
    };

    let (matched_playbook_id, auto_matched) = match (explicit_id, resolved_style_pack.as_ref()) {
        (Some(id), _) => (id.to_string(), false),
        (None, Some(sp)) => (sp.playbook_slug(), false),
        (None, None) => {
            let auto_id = match_builtin_playbook(context);
            if dna.playbook(auto_id).is_some() {
                (auto_id.to_string(), true)
            } else {
                (GLOBAL_DEFAULT_PLAYBOOK_ID.to_string(), true)
            }
        }
    };

    let matched_playbook_name = dna
        .playbook(&matched_playbook_id)
        .map(|p| p.name.clone())
        .or_else(|| resolved_style_pack.as_ref().map(|sp| sp.name.clone()))
        .unwrap_or_else(|| matched_playbook_id.clone());

    let mut inheritance_chain = if resolved_style_pack.is_some() {
        let mut chain = playbook_inheritance_chain(dna, PLAYBOOK_REELS_9X16_ID);
        chain.push(matched_playbook_id.clone());
        chain
    } else {
        playbook_inheritance_chain(dna, &matched_playbook_id)
    };
    let mut preferences = StructuredPreferences::default();
    let mut field_sources = BTreeMap::new();
    let mut pinned_notes = Vec::new();
    let mut seen_notes = BTreeSet::new();
    let mut active_rule_summaries = Vec::new();

    for scope_id in &inheritance_chain {
        if let Some(pb) = dna.playbook(scope_id) {
            let source_label = if scope_id == GLOBAL_DEFAULT_PLAYBOOK_ID {
                GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()
            } else {
                format!("playbook:{scope_id}")
            };
            preferences.merge_with_provenance(
                &pb.preferences,
                Some(&source_label),
                Some(&mut field_sources),
            );
            for note in &pb.pinned_notes {
                let norm = note.text.trim().to_ascii_lowercase();
                if seen_notes.insert(norm) {
                    pinned_notes.push(note.text.clone());
                }
            }
        } else if let Some(ref sp) = resolved_style_pack
            && *scope_id == sp.playbook_slug()
        {
            let sp_prefs = sp.to_structured_preferences();
            let label = format!("style_pack:{}", sp.id);
            preferences.merge_with_provenance(&sp_prefs, Some(&label), Some(&mut field_sources));
        }

        // Apply active learned/pinned rules scoped to this playbook in deterministic chronological order.
        let mut scoped_rules: Vec<_> = dna
            .rules
            .iter()
            .filter(|r| r.status == RuleStatus::Active && r.scope_playbook_id == *scope_id)
            .collect();
        scoped_rules.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        for rule in scoped_rules {
            let label = format!("rule:{}", rule.id);
            preferences.merge_with_provenance(
                &rule.preferences,
                Some(&label),
                Some(&mut field_sources),
            );
            if !rule.summary.trim().is_empty() {
                active_rule_summaries.push(rule.summary.clone());
            }
        }
    }

    let mut exclude_from_learning = false;
    if let Some(ov) = project_override {
        exclude_from_learning = ov.exclude_from_learning;
        let has_override_values = !ov.preferences.is_empty() || !ov.notes.is_empty();
        if !ov.preferences.is_empty() {
            preferences.merge_with_provenance(
                &ov.preferences,
                Some("project_override"),
                Some(&mut field_sources),
            );
        }
        for note in &ov.notes {
            let clean = note.trim();
            if !clean.is_empty() && seen_notes.insert(clean.to_ascii_lowercase()) {
                pinned_notes.push(clean.to_string());
            }
        }
        if has_override_values {
            inheritance_chain.push("project_override".to_string());
        }
    }

    let pending_suggestion_count = dna
        .rules
        .iter()
        .filter(|r| r.status == RuleStatus::PendingSuggestion)
        .count();

    let mut effective_brand_kit = dna.brand_kit.clone();
    if effective_brand_kit.is_unconfigured()
        && let Some(ref sp) = resolved_style_pack
    {
        let _ = sp.to_brand_kit_patch().apply_to(&mut effective_brand_kit);
    }

    EffectiveEditingStyle {
        brand_kit: effective_brand_kit,
        matched_playbook_id,
        matched_playbook_name,
        auto_matched,
        inheritance_chain,
        exclude_from_learning,
        preferences,
        field_sources,
        pinned_notes,
        active_rule_summaries,
        pending_suggestion_count,
    }
}
