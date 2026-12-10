//! Portable `.uglistyle` JSON codec with strict validation and privacy sanitization.
//! Strips private local file paths (`logo_asset_path`), project UUIDs, and observation logs.
use super::learning::{supersede_conflicting_rules, upsert_playbook};
use super::model::{
    CreatorBrandKit, EditingDnaError, GLOBAL_DEFAULT_PLAYBOOK_ID, GlobalEditingDna, LearnedRule,
    MAX_NOTE_LEN, MAX_PINNED_NOTES_PER_PLAYBOOK, PinnedRule, RuleOrigin, RuleStatus,
    StructuredPreferences, StylePlaybook, UGLISTYLE_SCHEMA_VERSION, is_builtin_playbook_id,
    sanitize_text, slugify_name,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const UGLISTYLE_FORMAT_TAG: &str = "uglistyle";
pub const MAX_UGLISTYLE_BYTES: usize = 512 * 1024;
pub const MAX_IMPORTED_RULES: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableStyleRule {
    pub preference_key: String,
    pub summary: String,
    #[serde(default)]
    pub preferences: StructuredPreferences,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortablePlaybook {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Hint of the source playbook context (e.g. `"reels_9x16"`, `"demo_16x9"`, `"global_default"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_context: Option<String>,
    #[serde(default)]
    pub preferences: StructuredPreferences,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_notes: Vec<String>,
}

/// Shareable `.uglistyle` versioned envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UgliStylePackage {
    pub format: String,
    pub schema_version: u32,
    pub exported_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ugli_core_version: String,
    pub playbook: PortablePlaybook,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_rules: Vec<PortableStyleRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand_kit: Option<CreatorBrandKit>,
}

/// Sanitized, validated result of parsing a `.uglistyle` document before committing to a store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedStyleBundle {
    pub playbook: StylePlaybook,
    pub rules: Vec<LearnedRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand_kit: Option<CreatorBrandKit>,
}

/// Export a single playbook (and optionally a sanitized Brand Kit) as portable `.uglistyle` JSON.
/// Private local paths (`logo_asset_path`), project UUIDs, and observation signals are always stripped.
pub fn export_style_profile(
    dna: &GlobalEditingDna,
    playbook_id: &str,
    include_brand_kit: bool,
) -> Result<String, EditingDnaError> {
    let pb = dna
        .playbook(playbook_id)
        .ok_or_else(|| EditingDnaError::not_found(format!("Playbook `{playbook_id}` not found")))?;

    let mut active_rules: Vec<PortableStyleRule> = dna
        .rules
        .iter()
        .filter(|r| r.status == RuleStatus::Active && r.scope_playbook_id == playbook_id)
        .map(|r| PortableStyleRule {
            preference_key: r.preference_key.clone(),
            summary: r.summary.clone(),
            preferences: r.preferences.clone(),
        })
        .collect();
    active_rules.truncate(MAX_IMPORTED_RULES);

    let package = UgliStylePackage {
        format: UGLISTYLE_FORMAT_TAG.to_string(),
        schema_version: UGLISTYLE_SCHEMA_VERSION,
        exported_at: Utc::now(),
        ugli_core_version: env!("CARGO_PKG_VERSION").to_string(),
        playbook: PortablePlaybook {
            name: pb.name.clone(),
            description: pb.description.clone(),
            source_context: Some(pb.id.clone()),
            preferences: pb.preferences.clone(),
            pinned_notes: pb.pinned_notes.iter().map(|n| n.text.clone()).collect(),
        },
        active_rules,
        brand_kit: include_brand_kit.then(|| dna.brand_kit.sanitized_for_export()),
    };

    serde_json::to_string_pretty(&package)
        .map_err(|e| EditingDnaError::storage(format!("could not encode .uglistyle: {e}")))
}

/// Parse, validate, and sanitize a `.uglistyle` JSON document into an `ImportedStyleBundle`.
pub fn import_style_profile(
    raw_json: &str,
    name_override: Option<&str>,
) -> Result<ImportedStyleBundle, EditingDnaError> {
    if raw_json.len() > MAX_UGLISTYLE_BYTES {
        return Err(EditingDnaError::invalid(
            "uglistyle",
            format!("file exceeds maximum size of {MAX_UGLISTYLE_BYTES} bytes"),
        ));
    }

    let raw_val: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| EditingDnaError::invalid("uglistyle", format!("invalid JSON: {e}")))?;

    if let Some(v) = raw_val
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
        && v > u64::from(UGLISTYLE_SCHEMA_VERSION)
    {
        return Err(EditingDnaError::NewerSchema { version: v as u32 });
    }

    let pkg: UgliStylePackage = serde_json::from_value(raw_val)
        .map_err(|e| EditingDnaError::invalid("uglistyle", format!("invalid schema: {e}")))?;

    if pkg.format != UGLISTYLE_FORMAT_TAG {
        return Err(EditingDnaError::invalid(
            "format",
            format!("expected `{UGLISTYLE_FORMAT_TAG}` format"),
        ));
    }
    if pkg.schema_version == 0 || pkg.schema_version > UGLISTYLE_SCHEMA_VERSION {
        return Err(EditingDnaError::NewerSchema {
            version: pkg.schema_version,
        });
    }

    let final_name_raw = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(pkg.playbook.name.as_str());
    let final_name = sanitize_text("playbook.name", final_name_raw, 80)?;
    if final_name.is_empty() {
        return Err(EditingDnaError::invalid(
            "playbook.name",
            "imported playbook name must be non-empty",
        ));
    }
    let description = sanitize_text(
        "playbook.description",
        &pkg.playbook.description,
        MAX_NOTE_LEN,
    )?;
    pkg.playbook.preferences.validate()?;

    if pkg.playbook.pinned_notes.len() > MAX_PINNED_NOTES_PER_PLAYBOOK {
        return Err(EditingDnaError::invalid(
            "playbook.pinnedNotes",
            format!("at most {MAX_PINNED_NOTES_PER_PLAYBOOK} pinned notes allowed"),
        ));
    }
    let mut pinned_notes = Vec::with_capacity(pkg.playbook.pinned_notes.len());
    for note in &pkg.playbook.pinned_notes {
        let clean = sanitize_text("playbook.pinnedNotes", note, MAX_NOTE_LEN)?;
        if !clean.is_empty() {
            pinned_notes.push(PinnedRule::new(clean)?);
        }
    }

    // Never allow imported playbooks to collide with built-in playbook IDs.
    let mut slug = slugify_name(&final_name);
    if is_builtin_playbook_id(&slug) {
        slug = format!("imported_{slug}");
    }

    let now = Utc::now();
    let playbook = StylePlaybook {
        id: slug.clone(),
        name: final_name,
        description,
        is_builtin: false,
        parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()),
        preferences: pkg.playbook.preferences,
        pinned_notes,
        created_at: now,
        updated_at: now,
    };
    playbook.validate()?;

    if pkg.active_rules.len() > MAX_IMPORTED_RULES {
        return Err(EditingDnaError::invalid(
            "activeRules",
            format!("at most {MAX_IMPORTED_RULES} rules allowed in .uglistyle"),
        ));
    }
    let mut rules = Vec::with_capacity(pkg.active_rules.len());
    for r in pkg.active_rules {
        let key = sanitize_text("activeRules.preferenceKey", &r.preference_key, 96)?;
        if key.is_empty() {
            return Err(EditingDnaError::invalid(
                "activeRules.preferenceKey",
                "must be non-empty",
            ));
        }
        let summary = sanitize_text("activeRules.summary", &r.summary, MAX_NOTE_LEN)?;
        if summary.is_empty() {
            return Err(EditingDnaError::invalid(
                "activeRules.summary",
                "must be non-empty",
            ));
        }
        r.preferences.validate()?;
        rules.push(LearnedRule {
            id: format!("rule-{}", Uuid::now_v7()),
            scope_playbook_id: slug.clone(),
            preference_key: key,
            summary,
            preferences: r.preferences,
            origin: RuleOrigin::ImportedStyle,
            confidence: 1.0,
            evidence_count: 1,
            distinct_project_ids: Vec::new(),
            last_observed_at: now,
            created_at: now,
            status: RuleStatus::Active,
            superseded_by: None,
            dismissed_never_ask: false,
            dismissed_until: None,
        });
    }

    // Sanitize optional brand kit and forcibly strip any crafted local filesystem logo path.
    let brand_kit = match pkg.brand_kit {
        Some(mut bk) => {
            bk.logo_asset_path = None;
            bk.validate_and_normalize()?;
            Some(bk)
        }
        None => None,
    };

    Ok(ImportedStyleBundle {
        playbook,
        rules,
        brand_kit,
    })
}

/// Commit a validated `ImportedStyleBundle` into `GlobalEditingDna`, assigning a unique custom
/// playbook ID if one with the same slug already exists.
pub fn apply_imported_style_bundle(
    dna: &mut GlobalEditingDna,
    mut bundle: ImportedStyleBundle,
    apply_brand_kit: bool,
) -> Result<StylePlaybook, EditingDnaError> {
    let base_id = bundle.playbook.id.clone();
    let mut unique_id = base_id.clone();
    let mut suffix = 2u32;
    while dna.playbook(&unique_id).is_some() || is_builtin_playbook_id(&unique_id) {
        unique_id = format!("{base_id}_{suffix}");
        suffix += 1;
    }
    bundle.playbook.id = unique_id.clone();
    for rule in &mut bundle.rules {
        rule.scope_playbook_id = unique_id.clone();
    }

    let saved = upsert_playbook(dna, bundle.playbook)?;
    for rule in bundle.rules {
        supersede_conflicting_rules(
            dna,
            &rule.scope_playbook_id,
            &rule.preference_key,
            &rule.preferences,
            &rule.id,
        );
        dna.rules.push(rule);
    }

    if apply_brand_kit && let Some(bk) = bundle.brand_kit {
        // Preserve any existing local managed logo when importing a portable brand kit.
        let existing_logo = dna.brand_kit.logo_asset_path.clone();
        dna.brand_kit = bk;
        dna.brand_kit.logo_asset_path = existing_logo;
    }

    dna.updated_at = Utc::now();
    Ok(saved)
}
