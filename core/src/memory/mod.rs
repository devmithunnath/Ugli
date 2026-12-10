//! Ugli Editing DNA, Brand Kit & Adaptive Learning Memory Engine v2 (Rust single source of truth).
//!
//! 100% of core logic lives here:
//! - Global file-locked atomic persistence (`editing-dna-v2.json`) + managed brand-assets folder
//! - `CreatorBrandKit` with strict validation & zero fabricated defaults
//! - Context-scoped `StylePlaybook`s (`Global -> Playbook -> Project Override`)
//! - Confidence scoring, 90+ day recency decay, anti-overfitting thresholds, and deterministic
//!   contradiction superseding
//! - Lossless v1 `StyleMemoryStore` migration
//! - Shareable `.uglistyle` portable JSON codec with strict privacy sanitization
pub mod codec;
pub mod defaults;
pub mod extractor;
pub mod learning;
pub mod model;
pub mod observer;
pub mod resolver;
pub mod store;

pub use codec::{
    ImportedStyleBundle, PortablePlaybook, PortableStyleRule, UGLISTYLE_FORMAT_TAG,
    UgliStylePackage, apply_imported_style_bundle, export_style_profile, import_style_profile,
};
pub use defaults::{
    BrandAnimationDefaults, ZoomDefaults, apply_caption_style_defaults,
    resolve_document_effective_style, resolved_animation_placement,
    resolved_brand_animation_fields, resolved_filter_defaults, resolved_music_defaults,
    resolved_transition_defaults, resolved_voice_lufs_default, resolved_zoom_defaults,
};
pub use extractor::{
    ExtractedStyleMetrics, ExtractedStyleReport, MAX_EXTRACTOR_PROJECTS, MIN_EXTRACTOR_PROJECTS,
    extract_style_profile, extract_style_profile_from_documents,
};
pub use learning::{
    AUTO_PROMOTE_MIN_CONFIDENCE, AUTO_PROMOTE_MIN_PROJECTS, DecayReport, ObservationInput,
    ObservationOutcome, PROMOTE_MIN_DISTINCT_PROJECTS, PROMOTE_MIN_SAME_CONTEXT_COUNT,
    RECENCY_GRACE_DAYS, RECENCY_HALF_LIFE_DAYS, SNOOZE_COOLDOWN_DAYS, accept_rule,
    apply_recency_decay, delete_playbook, dismiss_rule, migrate_from_v1, pin_rule,
    recency_decay_factor, record_observation, remove_rule, supersede_conflicting_rules,
    switch_rule_scope, upsert_playbook,
};
pub use model::{
    BrandKitPatch, CreatorBrandKit, DEFAULT_PRIMARY_ACCENT_HEX, DEFAULT_SECONDARY_TEXT_HEX,
    DEFAULT_SURFACE_HEX, EDITING_DNA_SCHEMA_VERSION, EditingDnaError, EffectiveEditingStyle,
    FontFamily, GLOBAL_DEFAULT_PLAYBOOK_ID, GlobalEditingDna, LearnedRule, MotionPlacement,
    ObservedSignal, PLAYBOOK_DEMO_16X9_ID, PLAYBOOK_REELS_9X16_ID, PLAYBOOK_SCREEN_TUTORIAL_ID,
    PLAYBOOK_TALKING_HEAD_16X9_ID, PinnedRule, ProjectStyleContext, ProjectStyleOverride,
    RuleOrigin, RuleStatus, SfxIntensity, SilenceMode, SourceModality, StructuredPreferences,
    StylePlaybook, UGLISTYLE_SCHEMA_VERSION, builtin_playbooks, is_builtin_playbook_id,
    is_valid_hex_color, normalize_hex_color, slugify_name,
};
pub use observer::{
    AiBaselineSnapshot, EXPORT_SHIPPED_WEIGHT, ExportLearningReceipt, MID_EDIT_TWEAK_WEIGHT,
    analyze_export_diff, observe_project_export_diff,
};
pub use resolver::{match_builtin_playbook, playbook_inheritance_chain, resolve_effective_style};
pub use store::{
    EDITING_DNA_FILENAME, EditingDnaStore, default_editing_dna_dir, set_editing_dna_dir_override,
};

use chrono::Utc;
use serde::Deserialize;
use std::path::Path;

fn open_store(directory: Option<String>) -> Result<EditingDnaStore, EditingDnaError> {
    let dir_path = directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    EditingDnaStore::open(dir_path)
}

fn serialize_dna(dna: &GlobalEditingDna) -> Result<String, EditingDnaError> {
    serde_json::to_string(dna).map_err(|e| EditingDnaError::storage(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinRuleRequest {
    #[serde(default = "default_global_scope_str")]
    scope_playbook_id: String,
    preference_key: String,
    summary: String,
    #[serde(default)]
    preferences: StructuredPreferences,
}

fn default_global_scope_str() -> String {
    GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()
}

/// Load the canonical `GlobalEditingDna` JSON snapshot (runs auto-migration & recency decay).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_load_json(directory: Option<String>) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let dna = store.load()?;
    serialize_dna(&dna)
}

/// Apply a partial `BrandKitPatch` JSON to the global Editing DNA store.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_update_brand_kit_json(
    directory: Option<String>,
    patch_json: String,
) -> Result<String, EditingDnaError> {
    let patch: BrandKitPatch = serde_json::from_str(&patch_json)
        .map_err(|e| EditingDnaError::invalid("brandKitPatch", e.to_string()))?;
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| patch.apply_to(&mut dna.brand_kit))?;
    serialize_dna(&dna)
}

/// Validate and copy a local PNG/SVG logo into Ugli's managed brand-assets folder.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_import_brand_logo(
    directory: Option<String>,
    source_path: String,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.import_brand_logo(Path::new(&source_path))?;
    serialize_dna(&dna)
}

/// Create or update a `StylePlaybook` (builtin or custom) in the global Editing DNA store.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_upsert_playbook_json(
    directory: Option<String>,
    playbook_json: String,
) -> Result<String, EditingDnaError> {
    let pb: StylePlaybook = serde_json::from_str(&playbook_json)
        .map_err(|e| EditingDnaError::invalid("playbook", e.to_string()))?;
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        upsert_playbook(dna, pb)?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Delete a custom `StylePlaybook` (built-in playbooks are protected).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_delete_playbook(
    directory: Option<String>,
    playbook_id: String,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| delete_playbook(dna, &playbook_id))?;
    serialize_dna(&dna)
}

/// Toggle global local edit-learning opt-in.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_set_learning_enabled(
    directory: Option<String>,
    enabled: bool,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        dna.learning_enabled = enabled;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Toggle optional high-confidence auto-promotion (`>= 0.90` across `>= 3` projects).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_set_auto_promote(
    directory: Option<String>,
    enabled: bool,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        dna.auto_promote_high_confidence = enabled;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Pin an explicit creator rule (supersedes conflicting rules in the same scope).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_pin_rule_json(
    directory: Option<String>,
    request_json: String,
) -> Result<String, EditingDnaError> {
    let req: PinRuleRequest = serde_json::from_str(&request_json)
        .map_err(|e| EditingDnaError::invalid("pinRuleRequest", e.to_string()))?;
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        pin_rule(
            dna,
            &req.scope_playbook_id,
            &req.preference_key,
            &req.summary,
            req.preferences,
        )?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Accept a pending learned suggestion into active rules.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_accept_rule(
    directory: Option<String>,
    rule_id: String,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        accept_rule(dna, &rule_id)?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Dismiss a pending suggestion (`never_ask = false` snoozes 14 days; `true` suppresses permanently).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_dismiss_rule(
    directory: Option<String>,
    rule_id: String,
    never_ask: bool,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        dismiss_rule(dna, &rule_id, never_ask, Utc::now())?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Permanently remove an active or pending rule.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_remove_rule(
    directory: Option<String>,
    rule_id: String,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| remove_rule(dna, &rule_id))?;
    serialize_dna(&dna)
}

/// Move a rule to another playbook scope (e.g. `reels_9x16` <-> `global_default`).
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_switch_rule_scope(
    directory: Option<String>,
    rule_id: String,
    new_scope_playbook_id: String,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        switch_rule_scope(dna, &rule_id, &new_scope_playbook_id)?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Reset all Editing DNA, Brand Kit, custom playbooks, learned rules, signals, and managed logos.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_reset(directory: Option<String>) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let assets_dir = store.brand_assets_dir();
    if assets_dir.exists() {
        let _ = std::fs::remove_dir_all(&assets_dir);
    }
    let mut fresh = GlobalEditingDna::default();
    store.save(&mut fresh)?;
    serialize_dna(&fresh)
}

/// Resolve `EffectiveEditingStyle` JSON for a given `ProjectStyleContext` and optional `ProjectStyleOverride`.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_resolve_effective_style_json(
    directory: Option<String>,
    project_context_json: String,
    project_override_json: Option<String>,
) -> Result<String, EditingDnaError> {
    let context: ProjectStyleContext = serde_json::from_str(&project_context_json)
        .map_err(|e| EditingDnaError::invalid("projectContext", e.to_string()))?;
    let override_opt: Option<ProjectStyleOverride> = match project_override_json {
        Some(raw) if !raw.trim().is_empty() && raw.trim() != "null" => {
            let ov: ProjectStyleOverride = serde_json::from_str(&raw)
                .map_err(|e| EditingDnaError::invalid("projectStyleOverride", e.to_string()))?;
            ov.validate()?;
            Some(ov)
        }
        _ => None,
    };
    let store = open_store(directory)?;
    let dna = store.load()?;
    let effective = resolve_effective_style(&dna, &context, override_opt.as_ref());
    serde_json::to_string(&effective).map_err(|e| EditingDnaError::storage(e.to_string()))
}

/// Export a playbook as a privacy-sanitized portable `.uglistyle` JSON string.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_export_uglistyle(
    directory: Option<String>,
    playbook_id: String,
    include_brand_kit: bool,
) -> Result<String, EditingDnaError> {
    let store = open_store(directory)?;
    let dna = store.load()?;
    export_style_profile(&dna, &playbook_id, include_brand_kit)
}

/// Import a portable `.uglistyle` JSON string into the global Editing DNA store.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_import_uglistyle(
    directory: Option<String>,
    raw_json: String,
    name_override: Option<String>,
    apply_brand_kit: bool,
) -> Result<String, EditingDnaError> {
    let bundle = import_style_profile(&raw_json, name_override.as_deref())?;
    let store = open_store(directory)?;
    let (dna, _) = store.transact(|dna| {
        apply_imported_style_bundle(dna, bundle, apply_brand_kit)?;
        Ok(())
    })?;
    serialize_dna(&dna)
}

/// Analyze 1..=5 finished `.ugli` project paths locally (0 LLM tokens) and return an
/// `ExtractedStyleReport` JSON preview without mutating the store yet.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_extract_style_profile_json(
    project_paths: Vec<String>,
    playbook_name: Option<String>,
) -> Result<String, EditingDnaError> {
    let path_bufs: Vec<std::path::PathBuf> = project_paths.into_iter().map(Into::into).collect();
    let refs: Vec<&Path> = path_bufs.iter().map(std::path::PathBuf::as_path).collect();
    let report = extract_style_profile(&refs, playbook_name.as_deref())?;
    serde_json::to_string(&report).map_err(|e| EditingDnaError::storage(e.to_string()))
}

/// Analyze 1..=5 finished `.ugli` projects locally (0 LLM tokens) and save the extracted
/// `StylePlaybook` directly into the global Editing DNA store.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn editing_dna_extract_and_save_playbook_json(
    directory: Option<String>,
    project_paths: Vec<String>,
    playbook_name: Option<String>,
) -> Result<String, EditingDnaError> {
    let path_bufs: Vec<std::path::PathBuf> = project_paths.into_iter().map(Into::into).collect();
    let refs: Vec<&Path> = path_bufs.iter().map(std::path::PathBuf::as_path).collect();
    let mut report = extract_style_profile(&refs, playbook_name.as_deref())?;
    let store = open_store(directory)?;
    let (dna, saved) = store.transact(|dna| {
        let base_id = report.playbook.id.clone();
        let mut unique_id = base_id.clone();
        let mut suffix = 2u32;
        while dna.playbook(&unique_id).is_some() || is_builtin_playbook_id(&unique_id) {
            unique_id = format!("{base_id}_{suffix}");
            suffix += 1;
        }
        report.playbook.id = unique_id;
        upsert_playbook(dna, report.playbook.clone())
    })?;
    report.playbook = saved;
    serde_json::to_string(&serde_json::json!({
        "report": report,
        "dna": dna
    }))
    .map_err(|e| EditingDnaError::storage(e.to_string()))
}
