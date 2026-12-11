//! M1 Verification Suite — Rust Core Editing DNA & Adaptive Memory Engine v2.
//! Covers global persistence, file locking, corrupt recovery, CreatorBrandKit + managed logo copy,
//! context-scoped StylePlaybooks & inheritance resolution, confidence/recency decay/anti-overfitting,
//! deterministic contradiction superseding, lossless v1 migration, .uglistyle codec, legacy .ugli
//! backward compatibility, and thin UniFFI JSON entry points.
use chrono::{Duration, Utc};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use ugli_core::{
    memory::{
        BrandKitPatch, CreatorBrandKit, DEFAULT_PRIMARY_ACCENT_HEX, DEFAULT_SECONDARY_TEXT_HEX,
        DEFAULT_SURFACE_HEX, EditingDnaError, EditingDnaStore, FontFamily,
        GLOBAL_DEFAULT_PLAYBOOK_ID, GlobalEditingDna, MotionPlacement, ObservationInput,
        PLAYBOOK_DEMO_16X9_ID, PLAYBOOK_REELS_9X16_ID, PLAYBOOK_SCREEN_TUTORIAL_ID,
        PLAYBOOK_TALKING_HEAD_16X9_ID, PinnedRule, ProjectStyleContext, ProjectStyleOverride,
        RuleOrigin, RuleStatus, SfxIntensity, SilenceMode, SourceModality, StructuredPreferences,
        StylePlaybook, accept_rule, apply_imported_style_bundle, apply_recency_decay,
        delete_playbook, dismiss_rule, editing_dna_export_uglistyle, editing_dna_import_brand_logo,
        editing_dna_import_uglistyle, editing_dna_load_json, editing_dna_pin_rule_json,
        editing_dna_reset, editing_dna_resolve_effective_style_json,
        editing_dna_set_learning_enabled, editing_dna_update_brand_kit_json,
        editing_dna_upsert_playbook_json, export_style_profile, import_style_profile,
        match_builtin_playbook, migrate_from_v1, pin_rule, recency_decay_factor,
        record_observation, remove_rule, resolve_effective_style, switch_rule_scope,
        upsert_playbook,
    },
    model::{
        audio_mix::AudioEndMode,
        project::{Project, ProjectCanvas},
        transition::TransitionKind,
    },
    project::{Document, load, save},
    settings::memory::{FeedbackSignalKind, StyleMemoryStore},
};
use uuid::Uuid;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-dna-m1-{label}-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn global_store_atomic_persistence_corrupt_recovery_and_concurrent_writes() {
    let dir = temp_dir("store-concurrency");
    let store = EditingDnaStore::open(Some(&dir)).unwrap();

    // Fresh store has all 5 built-in playbooks, learning off by default, and unconfigured brand kit.
    let initial = store.load().unwrap();
    assert!(!initial.learning_enabled);
    assert!(initial.brand_kit.is_unconfigured());
    assert_eq!(
        initial.brand_kit.primary_accent_hex,
        DEFAULT_PRIMARY_ACCENT_HEX
    );
    assert_eq!(
        initial.brand_kit.secondary_text_hex,
        DEFAULT_SECONDARY_TEXT_HEX
    );
    assert_eq!(initial.brand_kit.surface_hex, DEFAULT_SURFACE_HEX);
    assert_eq!(initial.playbooks.len(), 5);

    // Concurrent file-locked transactions from 8 threads never clobber each other.
    let store_arc = Arc::new(store.clone());
    let mut handles = Vec::new();
    for idx in 0..8 {
        let s = Arc::clone(&store_arc);
        handles.push(std::thread::spawn(move || {
            s.transact(|dna| {
                pin_rule(
                    dna,
                    GLOBAL_DEFAULT_PLAYBOOK_ID,
                    &format!("concurrent_key_{idx}"),
                    &format!("Rule #{idx}"),
                    StructuredPreferences::default(),
                )?;
                Ok(())
            })
            .unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let after_concurrent = store.load().unwrap();
    assert_eq!(after_concurrent.active_rules().len(), 8);

    // Trigger one more write so backup `.bak.json` contains all 8 rules, then corrupt main file.
    store
        .transact(|dna| {
            dna.brand_kit.display_name = Some("Mithun".into());
            Ok(())
        })
        .unwrap();
    std::fs::write(store.file_path(), b"{ this is not valid json").unwrap();

    // Load recovers cleanly from backup and preserves a `.corrupt-*.json` artifact.
    let recovered = store.load().unwrap();
    assert_eq!(recovered.active_rules().len(), 8);
    let has_corrupt_copy = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
    assert!(has_corrupt_copy, "corrupt file should be preserved");

    // Newer schema version fails explicitly with NewerSchema instead of silently clobbering.
    std::fs::write(
        store.file_path(),
        serde_json::to_vec(&json!({ "schemaVersion": 99 })).unwrap(),
    )
    .unwrap();
    let err = store.load().unwrap_err();
    assert!(matches!(err, EditingDnaError::NewerSchema { version: 99 }));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn brand_kit_patching_validation_and_managed_logo_copy() {
    let dir = temp_dir("brand-kit");
    let store = EditingDnaStore::open(Some(&dir)).unwrap();

    let patch: BrandKitPatch = serde_json::from_value(json!({
        "displayName": "  Mithun  ",
        "roleOrTagline": "Founder · Ugli",
        "brandName": "Ugli",
        "handleOrUrl": "ugli.video",
        "defaultCtaText": "Try Ugli today",
        "primaryAccentHex": "#ff5500",
        "preferredFontFamily": "mono",
        "preferredHookStyle": "hook_title_card",
        "preferredOutroStyle": "social_cta_endcard"
    }))
    .unwrap();
    let (dna, _) = store
        .transact(|dna| patch.apply_to(&mut dna.brand_kit))
        .unwrap();
    assert_eq!(dna.brand_kit.display_name.as_deref(), Some("Mithun"));
    assert_eq!(dna.brand_kit.primary_accent_hex, "#FF5500");
    assert_eq!(dna.brand_kit.preferred_font_family, FontFamily::Mono);
    assert!(!dna.brand_kit.is_unconfigured());

    // Partial patch clears one field with explicit null while leaving omitted fields untouched.
    let clear_patch: BrandKitPatch = serde_json::from_value(json!({
        "roleOrTagline": null
    }))
    .unwrap();
    let (dna2, _) = store
        .transact(|dna| clear_patch.apply_to(&mut dna.brand_kit))
        .unwrap();
    assert_eq!(dna2.brand_kit.display_name.as_deref(), Some("Mithun"));
    assert_eq!(dna2.brand_kit.role_or_tagline, None);

    // Reject invalid hex color.
    let bad_hex: BrandKitPatch =
        serde_json::from_value(json!({ "primaryAccentHex": "not-a-color" })).unwrap();
    assert!(bad_hex.apply_to(&mut CreatorBrandKit::default()).is_err());

    // Managed logo copy: valid PNG is copied into managed brand-assets folder; deleting original
    // does not break the stored logo!
    let src_png = dir.join("source-logo.png");
    image::RgbaImage::new(16, 16).save(&src_png).unwrap();

    let (dna_with_logo, managed_path) = store.import_brand_logo(&src_png).unwrap();
    assert!(managed_path.starts_with(store.brand_assets_dir()));
    assert_eq!(
        dna_with_logo.brand_kit.logo_asset_path,
        Some(managed_path.clone())
    );
    std::fs::remove_file(&src_png).unwrap();
    assert!(
        managed_path.exists(),
        "managed logo survives moving/deleting original"
    );

    // Reject bogus PNG magic bytes and SVG containing <script>.
    let fake_png = dir.join("bogus.png");
    std::fs::write(&fake_png, b"not really a png").unwrap();
    assert!(store.import_brand_logo(&fake_png).is_err());

    let xss_svg = dir.join("bad.svg");
    std::fs::write(&xss_svg, "<svg><script>alert(1)</script></svg>").unwrap();
    assert!(store.import_brand_logo(&xss_svg).is_err());

    // Valid SVG succeeds and replaces previous managed PNG.
    let good_svg = dir.join("good.svg");
    std::fs::write(
        &good_svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
    )
    .unwrap();
    let (_, managed_svg) = store.import_brand_logo(&good_svg).unwrap();
    assert!(managed_svg.exists());
    assert!(
        !managed_path.exists(),
        "replaced managed logo should be cleaned up"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playbook_auto_matching_inheritance_and_project_override_precedence() {
    // 1. Auto-matching across all 4 built-in contexts.
    assert_eq!(
        match_builtin_playbook(&ProjectStyleContext {
            canvas: ProjectCanvas::Vertical9x16,
            is_portrait: true,
            modality: SourceModality::TalkingHead,
            has_camera: true,
            ..Default::default()
        }),
        PLAYBOOK_REELS_9X16_ID
    );
    assert_eq!(
        match_builtin_playbook(&ProjectStyleContext {
            canvas: ProjectCanvas::Landscape16x9,
            modality: SourceModality::CameraAndScreen,
            has_camera: true,
            has_screen_capture: true,
            ..Default::default()
        }),
        PLAYBOOK_DEMO_16X9_ID
    );
    assert_eq!(
        match_builtin_playbook(&ProjectStyleContext {
            canvas: ProjectCanvas::Landscape16x9,
            modality: SourceModality::TalkingHead,
            has_camera: true,
            ..Default::default()
        }),
        PLAYBOOK_TALKING_HEAD_16X9_ID
    );
    assert_eq!(
        match_builtin_playbook(&ProjectStyleContext {
            canvas: ProjectCanvas::Landscape16x9,
            modality: SourceModality::ScreenOnly,
            has_screen_capture: true,
            has_mouse_telemetry: true,
            ..Default::default()
        }),
        PLAYBOOK_SCREEN_TUTORIAL_ID
    );

    // 2. Deterministic Global -> Playbook -> Custom Playbook -> Active Rules -> Project Override.
    let mut dna = GlobalEditingDna::default();

    let mut global_pb = dna.playbook(GLOBAL_DEFAULT_PLAYBOOK_ID).unwrap().clone();
    global_pb.preferences.voice_polish_enabled = Some(true);
    global_pb.preferences.voice_target_lufs = Some(-14.0);
    global_pb.preferences.default_music_gain_db = Some(-16.0);
    global_pb.preferences.music_enabled = Some(true);
    global_pb
        .pinned_notes
        .push(PinnedRule::new("Always spell Ugli capitalized").unwrap());
    upsert_playbook(&mut dna, global_pb).unwrap();

    let mut reels_pb = dna.playbook(PLAYBOOK_REELS_9X16_ID).unwrap().clone();
    reels_pb.preferences.silence_mode = Some(SilenceMode::Faster);
    reels_pb.preferences.caption_max_words = Some(3);
    reels_pb.preferences.active_word_highlight = Some(true);
    reels_pb.preferences.default_music_gain_db = Some(-20.0);
    reels_pb.preferences.preferred_transitions = Some(vec![TransitionKind::ZoomIn]);
    reels_pb.preferences.music_end_mode = Some(AudioEndMode::MusicalSting);
    reels_pb.preferences.sfx_intensity = Some(SfxIntensity::Punchy);
    reels_pb
        .pinned_notes
        .push(PinnedRule::new("Keep hook under 3s").unwrap());
    upsert_playbook(&mut dna, reels_pb).unwrap();

    // Custom playbook inheriting from reels_9x16.
    let now = Utc::now();
    let custom = StylePlaybook {
        id: "client_launch_reels".into(),
        name: "Client Launch Reels".into(),
        description: "Snappy launch reels".into(),
        is_builtin: false,
        parent_playbook_id: Some(PLAYBOOK_REELS_9X16_ID.into()),
        preferences: StructuredPreferences {
            caption_max_words: Some(2),
            default_placement: Some(MotionPlacement::Top),
            ..Default::default()
        },
        pinned_notes: vec![PinnedRule::new("End with CTA card").unwrap()],
        created_at: now,
        updated_at: now,
    };
    upsert_playbook(&mut dna, custom).unwrap();

    // Active rule on reels_9x16 overrides reels_9x16 playbook's default_music_gain_db.
    let active_rule = pin_rule(
        &mut dna,
        PLAYBOOK_REELS_9X16_ID,
        "default_music_gain_db",
        "Keep Reels music at -21 dB",
        StructuredPreferences {
            default_music_gain_db: Some(-21.0),
            ..Default::default()
        },
    )
    .unwrap();

    let ctx = ProjectStyleContext {
        canvas: ProjectCanvas::Vertical9x16,
        is_portrait: true,
        modality: SourceModality::TalkingHead,
        has_camera: true,
        ..Default::default()
    };

    // Per-project override selects custom playbook and mutes music "Just for this video".
    let project_ov = ProjectStyleOverride {
        playbook_id: Some("client_launch_reels".into()),
        exclude_from_learning: true,
        preferences: StructuredPreferences {
            music_enabled: Some(false),
            ..Default::default()
        },
        notes: vec!["Serious announcement — no background music".into()],
    };

    let resolved = resolve_effective_style(&dna, &ctx, Some(&project_ov));
    assert_eq!(resolved.matched_playbook_id, "client_launch_reels");
    assert!(!resolved.auto_matched);
    assert!(resolved.exclude_from_learning);
    assert_eq!(
        resolved.inheritance_chain,
        vec![
            GLOBAL_DEFAULT_PLAYBOOK_ID,
            PLAYBOOK_REELS_9X16_ID,
            "client_launch_reels",
            "project_override"
        ]
    );
    // Inherited from global_default:
    assert_eq!(resolved.preferences.voice_polish_enabled, Some(true));
    assert_eq!(resolved.preferences.voice_target_lufs, Some(-14.0));
    assert_eq!(
        resolved
            .field_sources
            .get("voice_polish_enabled")
            .map(String::as_str),
        Some("global_default")
    );
    // Inherited from reels_9x16 playbook + overridden by reels_9x16 active rule:
    assert_eq!(resolved.preferences.silence_mode, Some(SilenceMode::Faster));
    assert_eq!(resolved.preferences.default_music_gain_db, Some(-21.0));
    assert_eq!(
        resolved
            .field_sources
            .get("default_music_gain_db")
            .map(String::as_str),
        Some(format!("rule:{}", active_rule.id).as_str())
    );
    // Overridden by client_launch_reels:
    assert_eq!(resolved.preferences.caption_max_words, Some(2));
    assert_eq!(
        resolved.preferences.default_placement,
        Some(MotionPlacement::Top)
    );
    // Overridden by project_override:
    assert_eq!(resolved.preferences.music_enabled, Some(false));
    assert_eq!(
        resolved
            .field_sources
            .get("music_enabled")
            .map(String::as_str),
        Some("project_override")
    );
    assert_eq!(resolved.pinned_notes.len(), 4);

    // Removing the active rule cleanly reverts default_music_gain_db back to reels_9x16 (-20.0)!
    remove_rule(&mut dna, &active_rule.id).unwrap();
    let after_remove = resolve_effective_style(&dna, &ctx, None);
    assert!(after_remove.auto_matched);
    assert_eq!(after_remove.matched_playbook_id, PLAYBOOK_REELS_9X16_ID);
    assert_eq!(after_remove.preferences.default_music_gain_db, Some(-20.0));
    assert_eq!(after_remove.preferences.music_enabled, Some(true));

    // Built-in playbooks cannot be deleted; custom playbooks can.
    assert!(delete_playbook(&mut dna, PLAYBOOK_REELS_9X16_ID).is_err());
    delete_playbook(&mut dna, "client_launch_reels").unwrap();
    assert!(dna.playbook("client_launch_reels").is_none());
}

#[test]
fn anti_overfitting_confidence_decay_cooldown_and_contradiction_superseding() {
    let mut dna = GlobalEditingDna::default();
    let t0 = Utc::now();
    let p1 = Uuid::now_v7();
    let p2 = Uuid::now_v7();
    let p3 = Uuid::now_v7();

    // 1. Learning disabled by default -> observations are ignored.
    let ignored = record_observation(
        &mut dna,
        ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: PLAYBOOK_REELS_9X16_ID.into(),
            preference_key: "default_music_gain_db".into(),
            summary: "Keep Reels music at -21 dB".into(),
            project_id: Some(p1),
            weight: 3.0,
            numeric_value: Some(-21.0),
            categorical_value: None,
            preferences: StructuredPreferences {
                default_music_gain_db: Some(-21.0),
                ..Default::default()
            },
            observed_at: Some(t0),
        },
    )
    .unwrap();
    assert!(!ignored.recorded);
    assert!(dna.signals.is_empty());

    dna.learning_enabled = true;

    // 2. Single project observation NEVER promotes (anti-overfitting!).
    let single = record_observation(
        &mut dna,
        ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: PLAYBOOK_REELS_9X16_ID.into(),
            preference_key: "default_music_gain_db".into(),
            summary: "Keep Reels music at -21 dB".into(),
            project_id: Some(p1),
            weight: 3.0,
            numeric_value: Some(-21.0),
            categorical_value: None,
            preferences: StructuredPreferences {
                default_music_gain_db: Some(-21.0),
                ..Default::default()
            },
            observed_at: Some(t0),
        },
    )
    .unwrap();
    assert!(single.recorded);
    assert!(single.promoted_rule.is_none());
    assert!(dna.pending_suggestions().is_empty());
    assert!(dna.active_rules().is_empty());

    // 3. Second distinct project with consistent value promotes to PendingSuggestion (NOT Active yet!).
    let second = record_observation(
        &mut dna,
        ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: PLAYBOOK_REELS_9X16_ID.into(),
            preference_key: "default_music_gain_db".into(),
            summary: "Keep Reels music at -21 dB".into(),
            project_id: Some(p2),
            weight: 3.0,
            numeric_value: Some(-20.5),
            categorical_value: None,
            preferences: StructuredPreferences {
                default_music_gain_db: Some(-21.0),
                ..Default::default()
            },
            observed_at: Some(t0 + Duration::hours(1)),
        },
    )
    .unwrap();
    let sug = second
        .promoted_rule
        .expect("should promote to pending suggestion");
    assert_eq!(sug.status, RuleStatus::PendingSuggestion);
    assert_eq!(sug.distinct_project_ids.len(), 2);
    assert!(dna.active_rules().is_empty());

    // 4. High-variance numeric overrides in another key must NOT promote.
    for (proj, val) in [(p1, -6.0), (p2, -26.0), (p3, -12.0)] {
        let res = record_observation(
            &mut dna,
            ObservationInput {
                kind: FeedbackSignalKind::AudioAdjusted,
                scope_playbook_id: PLAYBOOK_DEMO_16X9_ID.into(),
                preference_key: "default_music_gain_db".into(),
                summary: "Noisy music gain".into(),
                project_id: Some(proj),
                weight: 1.0,
                numeric_value: Some(val),
                categorical_value: None,
                preferences: StructuredPreferences {
                    default_music_gain_db: Some(val),
                    ..Default::default()
                },
                observed_at: Some(t0),
            },
        )
        .unwrap();
        assert!(
            res.promoted_rule.is_none(),
            "high variance must block promotion"
        );
    }

    // 5. Accept suggestion -> becomes Active; then pin a contradicting value -> older is Superseded!
    let accepted = accept_rule(&mut dna, &sug.id).unwrap();
    assert_eq!(accepted.status, RuleStatus::Active);

    let pinned_override = pin_rule(
        &mut dna,
        PLAYBOOK_REELS_9X16_ID,
        "default_music_gain_db",
        "Actually keep Reels music at -18 dB",
        StructuredPreferences {
            default_music_gain_db: Some(-18.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pinned_override.origin, RuleOrigin::Pinned);
    assert_eq!(pinned_override.confidence, 1.0);

    let old_rule = dna.rules.iter().find(|r| r.id == accepted.id).unwrap();
    assert_eq!(old_rule.status, RuleStatus::Superseded);
    assert_eq!(
        old_rule.superseded_by.as_deref(),
        Some(pinned_override.id.as_str())
    );
    assert_eq!(
        dna.active_rules()
            .iter()
            .filter(|r| r.scope_playbook_id == PLAYBOOK_REELS_9X16_ID
                && r.preference_key == "default_music_gain_db")
            .count(),
        1,
        "zero conflicting active rules may coexist"
    );

    // 6. Auto-promote when explicitly opted-in (>= 0.90 confidence across >= 3 distinct projects).
    dna.auto_promote_high_confidence = true;
    let mut auto_promoted_rule = None;
    for proj in [p1, p2, p3] {
        let out = record_observation(
            &mut dna,
            ObservationInput {
                kind: FeedbackSignalKind::CaptionStyled,
                scope_playbook_id: PLAYBOOK_REELS_9X16_ID.into(),
                preference_key: "caption_max_words".into(),
                summary: "Use 3-word kinetic captions".into(),
                project_id: Some(proj),
                weight: 3.0,
                numeric_value: Some(3.0),
                categorical_value: None,
                preferences: StructuredPreferences {
                    caption_max_words: Some(3),
                    ..Default::default()
                },
                observed_at: Some(t0),
            },
        )
        .unwrap();
        if out.auto_promoted {
            auto_promoted_rule = out.promoted_rule;
        }
    }
    let auto_rule = auto_promoted_rule.expect("opt-in auto-promotion should trigger at 3 exports");
    assert_eq!(auto_rule.status, RuleStatus::Active);
    assert!(auto_rule.confidence >= 0.90);

    // 7. Recency decay: observed rule decays after 180+ days, while pinned rule stays 1.0!
    assert!((recency_decay_factor(89.0) - 1.0).abs() < 1e-6);
    assert!((recency_decay_factor(180.0) - 0.5).abs() < 1e-4);
    let report = apply_recency_decay(&mut dna, t0 + Duration::days(210));
    assert!(report.rules_decayed >= 1);
    let decayed_obs = dna.rules.iter().find(|r| r.id == auto_rule.id).unwrap();
    let still_pinned = dna
        .rules
        .iter()
        .find(|r| r.id == pinned_override.id)
        .unwrap();
    assert!(decayed_obs.confidence < auto_rule.confidence);
    assert_eq!(still_pinned.confidence, 1.0);

    // 8. Dismiss ("Never ask") suppresses future nagging for that (scope, key).
    dna.auto_promote_high_confidence = false;
    let mut color_sug_id = None;
    for proj in [p1, p2] {
        let out = record_observation(
            &mut dna,
            ObservationInput {
                kind: FeedbackSignalKind::ColorGraded,
                scope_playbook_id: PLAYBOOK_TALKING_HEAD_16X9_ID.into(),
                preference_key: "preferred_color_preset".into(),
                summary: "Use warm_cinema preset".into(),
                project_id: Some(proj),
                weight: 1.5,
                numeric_value: None,
                categorical_value: Some("warm_cinema".into()),
                preferences: StructuredPreferences {
                    preferred_color_preset: Some("warm_cinema".into()),
                    ..Default::default()
                },
                observed_at: Some(t0),
            },
        )
        .unwrap();
        if let Some(r) = out.promoted_rule {
            color_sug_id = Some(r.id);
        }
    }
    let cid = color_sug_id.unwrap();
    let dismissed = dismiss_rule(&mut dna, &cid, true, t0).unwrap();
    assert_eq!(dismissed.status, RuleStatus::Dismissed);
    assert!(dismissed.dismissed_never_ask);

    let suppressed = record_observation(
        &mut dna,
        ObservationInput {
            kind: FeedbackSignalKind::ColorGraded,
            scope_playbook_id: PLAYBOOK_TALKING_HEAD_16X9_ID.into(),
            preference_key: "preferred_color_preset".into(),
            summary: "Use warm_cinema preset".into(),
            project_id: Some(p3),
            weight: 3.0,
            numeric_value: None,
            categorical_value: Some("warm_cinema".into()),
            preferences: StructuredPreferences {
                preferred_color_preset: Some("warm_cinema".into()),
                ..Default::default()
            },
            observed_at: Some(t0 + Duration::days(365)),
        },
    )
    .unwrap();
    assert!(suppressed.suppressed_by_cooldown);
    assert!(suppressed.promoted_rule.is_none());

    // 9. Switch scope moves rule cleanly and supersedes conflicts in destination scope.
    let moved =
        switch_rule_scope(&mut dna, &pinned_override.id, GLOBAL_DEFAULT_PLAYBOOK_ID).unwrap();
    assert_eq!(moved.scope_playbook_id, GLOBAL_DEFAULT_PLAYBOOK_ID);
}

#[test]
fn lossless_v1_migration_and_legacy_project_package_compatibility() {
    let dir = temp_dir("v1-migration");

    // Seed a legacy v1 style_memory.json file in the directory before v2 ever exists.
    let mut v1 = StyleMemoryStore {
        enabled: true,
        ..Default::default()
    };
    let prefs = StructuredPreferences {
        default_music_gain_db: Some(-19.5),
        caption_max_words: Some(3),
        preferred_color_preset: Some("clean_studio".into()),
        avoid_face_zone: Some(true),
        ..Default::default()
    };
    v1.record_signal_with_preferences(
        FeedbackSignalKind::AudioAdjusted,
        "music_level",
        "Keep music soft at -19.5 dB",
        None,
        Some(1200),
        Some(prefs.clone()),
    );
    v1.record_signal_with_preferences(
        FeedbackSignalKind::AudioAdjusted,
        "music_level",
        "Keep music soft at -19.5 dB",
        None,
        Some(4800),
        Some(prefs),
    );
    let sug_id = v1.suggestions[0].id.clone();
    v1.accept_suggestion(&sug_id).unwrap();
    v1.save(&dir.join("style_memory.json")).unwrap();

    // First v2 store load automatically migrates v1 losslessly and writes editing-dna-v2.json!
    let store = EditingDnaStore::open(Some(&dir)).unwrap();
    let mut dna = store.load().unwrap();
    assert!(store.file_path().exists());
    assert!(dna.learning_enabled, "opt-in flag must be preserved");
    assert_eq!(dna.active_rules().len(), 1);
    assert_eq!(
        dna.active_rules()[0].preferences.default_music_gain_db,
        Some(-19.5)
    );
    assert_eq!(
        dna.active_rules()[0]
            .preferences
            .preferred_color_preset
            .as_deref(),
        Some("clean_studio")
    );
    assert_eq!(dna.signals.len(), 2);

    // Idempotent second migration does not duplicate rules or signals.
    let dup = migrate_from_v1(&mut dna, &v1, None);
    assert_eq!(dup, 0);
    assert_eq!(dna.active_rules().len(), 1);

    // Legacy Project JSON without `project_style_override` deserializes cleanly as None.
    let project = Project::new("Legacy Compat".into(), "default".into());
    let mut raw = serde_json::to_value(&project).unwrap();
    assert!(
        raw.get("project_style_override").is_none(),
        "None project_style_override must be omitted on serialize"
    );
    let legacy_loaded: Project = serde_json::from_value(raw.clone()).unwrap();
    assert!(legacy_loaded.project_style_override.is_none());

    // Project WITH `project_style_override` round-trips cleanly through `.ugli` package save/open.
    let mut proj_with_ov = Project::new("Override Pkg".into(), "default".into());
    proj_with_ov.project_style_override = Some(ProjectStyleOverride {
        playbook_id: Some(PLAYBOOK_REELS_9X16_ID.into()),
        exclude_from_learning: true,
        preferences: StructuredPreferences {
            music_enabled: Some(false),
            ..Default::default()
        },
        notes: vec!["Mute music for serious update".into()],
    });
    let pkg_path = dir.join("OverridePkg.ugli");
    save(&pkg_path, &Document::empty(proj_with_ov)).unwrap();
    let reopened = load(&pkg_path).unwrap();
    let ov = reopened
        .document
        .project
        .project_style_override
        .as_ref()
        .expect("project_style_override persisted");
    assert!(ov.exclude_from_learning);
    assert_eq!(ov.preferences.music_enabled, Some(false));
    let _ = raw.take();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn uglistyle_codec_round_trip_privacy_sanitization_and_uniffi_bridge() {
    let dir = temp_dir("uglistyle-uniffi");
    let dir_str = dir.to_string_lossy().to_string();

    // Populate via UniFFI bridge functions!
    let _ = editing_dna_set_learning_enabled(Some(dir_str.clone()), true).unwrap();
    let _ = editing_dna_update_brand_kit_json(
        Some(dir_str.clone()),
        json!({
            "displayName": "Mithun",
            "brandName": "Ugli",
            "handleOrUrl": "@ugli",
            "primaryAccentHex": "#FF5500"
        })
        .to_string(),
    )
    .unwrap();

    // Import a local logo so we can prove `.uglistyle` strips local filesystem paths.
    let logo_file = dir.join("private-logo.png");
    image::RgbaImage::new(16, 16).save(&logo_file).unwrap();
    let _ = editing_dna_import_brand_logo(
        Some(dir_str.clone()),
        logo_file.to_string_lossy().to_string(),
    )
    .unwrap();

    let mut dna: GlobalEditingDna =
        serde_json::from_str(&editing_dna_load_json(Some(dir_str.clone())).unwrap()).unwrap();
    let mut reels = dna.playbook(PLAYBOOK_REELS_9X16_ID).unwrap().clone();
    reels.preferences.caption_max_words = Some(3);
    reels.preferences.default_music_gain_db = Some(-21.0);
    reels.preferences.zoom_scale_range = Some([1.08, 1.32]);
    let _ = editing_dna_upsert_playbook_json(
        Some(dir_str.clone()),
        serde_json::to_string(&reels).unwrap(),
    )
    .unwrap();

    let _ = editing_dna_pin_rule_json(
        Some(dir_str.clone()),
        json!({
            "scopePlaybookId": PLAYBOOK_REELS_9X16_ID,
            "preferenceKey": "highlight_color_hex",
            "summary": "Highlight active words in Ugli Pulp",
            "preferences": { "highlightColorHex": "#FF5500", "activeWordHighlight": true }
        })
        .to_string(),
    )
    .unwrap();

    // 1. Export WITHOUT brand kit: brandKit omitted, no local paths, no project UUIDs.
    let exported_no_bk =
        editing_dna_export_uglistyle(Some(dir_str.clone()), PLAYBOOK_REELS_9X16_ID.into(), false)
            .unwrap();
    assert!(!exported_no_bk.contains("brandKit"));
    assert!(!exported_no_bk.contains("brand-assets"));
    assert!(!exported_no_bk.contains("distinctProjectIds"));
    assert!(!exported_no_bk.contains("Mithun"));

    // 2. Export WITH brand kit: brandName included, local logoAssetPath STILL stripped!
    let exported_with_bk =
        editing_dna_export_uglistyle(Some(dir_str.clone()), PLAYBOOK_REELS_9X16_ID.into(), true)
            .unwrap();
    assert!(exported_with_bk.contains("\"brandName\": \"Ugli\""));
    assert!(!exported_with_bk.contains("logoAssetPath"));
    assert!(!exported_with_bk.contains("brand-assets"));

    // 3. Import into a fresh store via UniFFI with a name override.
    let dir2 = temp_dir("uglistyle-import");
    let dir2_str = dir2.to_string_lossy().to_string();
    let imported_dna_json = editing_dna_import_uglistyle(
        Some(dir2_str.clone()),
        exported_with_bk.clone(),
        Some("Team Viral Reels".into()),
        true,
    )
    .unwrap();
    let imported_dna: GlobalEditingDna = serde_json::from_str(&imported_dna_json).unwrap();
    assert_eq!(imported_dna.brand_kit.brand_name.as_deref(), Some("Ugli"));
    assert!(imported_dna.brand_kit.logo_asset_path.is_none());
    let imported_pb = imported_dna
        .playbook("team_viral_reels")
        .expect("imported playbook");
    assert!(!imported_pb.is_builtin);
    assert_eq!(imported_pb.preferences.caption_max_words, Some(3));
    assert_eq!(imported_pb.preferences.default_music_gain_db, Some(-21.0));
    assert!(imported_dna.active_rules().iter().any(
        |r| r.origin == RuleOrigin::ImportedStyle && r.scope_playbook_id == "team_viral_reels"
    ));

    // Resolve effective style via UniFFI using imported playbook!
    let resolved_json = editing_dna_resolve_effective_style_json(
        Some(dir2_str.clone()),
        json!({ "canvas": "Vertical9x16", "isPortrait": true }).to_string(),
        Some(json!({ "playbookId": "team_viral_reels" }).to_string()),
    )
    .unwrap();
    let resolved_val: serde_json::Value = serde_json::from_str(&resolved_json).unwrap();
    assert_eq!(resolved_val["matchedPlaybookId"], "team_viral_reels");
    assert_eq!(resolved_val["preferences"]["captionMaxWords"], 3);
    assert_eq!(resolved_val["preferences"]["highlightColorHex"], "#FF5500");

    // 4. Codec rejects tampered schemaVersion, invalid values, and strips crafted logoAssetPath.
    let mut tampered: serde_json::Value = serde_json::from_str(&exported_with_bk).unwrap();
    tampered["brandKit"]["logoAssetPath"] = json!("/etc/passwd");
    let parsed_safe = import_style_profile(&tampered.to_string(), None).unwrap();
    assert!(
        parsed_safe
            .brand_kit
            .as_ref()
            .unwrap()
            .logo_asset_path
            .is_none(),
        "crafted logoAssetPath must be stripped on import"
    );
    apply_imported_style_bundle(&mut dna, parsed_safe, false).unwrap();

    tampered["schemaVersion"] = json!(99);
    assert!(matches!(
        import_style_profile(&tampered.to_string(), None),
        Err(EditingDnaError::NewerSchema { version: 99 })
    ));

    // Direct export_style_profile error on unknown playbook.
    assert!(matches!(
        export_style_profile(&dna, "does_not_exist", false),
        Err(EditingDnaError::NotFound { .. })
    ));

    // 5. Reset wipes DNA, custom playbooks, rules, and managed brand-assets folder cleanly.
    let reset_json = editing_dna_reset(Some(dir_str)).unwrap();
    let reset_dna: GlobalEditingDna = serde_json::from_str(&reset_json).unwrap();
    assert!(reset_dna.brand_kit.is_unconfigured());
    assert!(reset_dna.rules.is_empty());
    assert!(!dir.join("brand-assets").exists());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn project_style_context_from_project_and_same_context_three_override_promotion_with_snooze() {
    use ugli_core::model::{
        SourceId,
        recording_layout::{
            PictureLayer, PictureLayout, PictureScene, PictureSource, RecordingPictureEdits,
        },
        source::{Fingerprint, Source},
    };
    use ugli_core::time::{FLICKS_PER_SECOND, FrameRate, Time};

    let make_layer = |visible: bool| PictureLayer {
        crop: None,
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
        radius: 0.0,
        visible,
        fill: true,
        quarter_turns: 0,
    };

    // 1. Real 16:9 project with both screen + camera layers -> auto-matches `demo_16x9`.
    let mut demo_proj = Project::with_canvas(
        "Product Demo".into(),
        "default".into(),
        ProjectCanvas::Landscape16x9,
    );
    let sid = SourceId::new();
    demo_proj
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("demo.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 1024,
                modified_at: Utc::now(),
                duration: Time(10 * FLICKS_PER_SECOND),
            },
            duration: Time(10 * FLICKS_PER_SECOND),
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        })
        .unwrap();
    demo_proj.replace_picture_edits(RecordingPictureEdits {
        source_id: sid.as_uuid().to_string(),
        default_layout: Some(PictureLayout {
            explicit_canvases: 1,
            landscape: PictureScene {
                screen: make_layer(true),
                camera: make_layer(true),
                front: PictureSource::Camera,
            },
            portrait: PictureScene {
                screen: make_layer(true),
                camera: make_layer(true),
                front: PictureSource::Camera,
            },
        }),
        sections: vec![],
    });
    let demo_ctx = ProjectStyleContext::from_project(&demo_proj, false);
    assert_eq!(demo_ctx.modality, SourceModality::CameraAndScreen);
    assert_eq!(match_builtin_playbook(&demo_ctx), PLAYBOOK_DEMO_16X9_ID);

    // 2. Same-context >= 3 consistent manual overrides promote even within one project,
    // and "Not now" snooze suppresses for 14 days then allows re-suggestion after expiry.
    let mut dna = GlobalEditingDna {
        learning_enabled: true,
        ..Default::default()
    };
    let t0 = Utc::now();
    let single_proj = Uuid::now_v7();
    let make_obs = |at| ObservationInput {
        kind: FeedbackSignalKind::CaptionStyled,
        scope_playbook_id: PLAYBOOK_DEMO_16X9_ID.into(),
        preference_key: "caption_preset".into(),
        summary: "Use bold captions on demos".into(),
        project_id: Some(single_proj),
        weight: 1.0,
        numeric_value: None,
        categorical_value: Some("bold".into()),
        preferences: StructuredPreferences {
            caption_preset: Some("bold".into()),
            ..Default::default()
        },
        observed_at: Some(at),
    };

    assert!(
        record_observation(&mut dna, make_obs(t0))
            .unwrap()
            .promoted_rule
            .is_none()
    );
    assert!(
        record_observation(&mut dna, make_obs(t0 + Duration::minutes(1)))
            .unwrap()
            .promoted_rule
            .is_none()
    );
    let third = record_observation(&mut dna, make_obs(t0 + Duration::minutes(2))).unwrap();
    let sug = third
        .promoted_rule
        .expect("3 consistent same-context overrides should propose suggestion");
    assert_eq!(sug.status, RuleStatus::PendingSuggestion);

    // Snooze ("Not now" = 14 days).
    dismiss_rule(&mut dna, &sug.id, false, t0 + Duration::minutes(3)).unwrap();
    let during_snooze = record_observation(&mut dna, make_obs(t0 + Duration::days(7))).unwrap();
    assert!(during_snooze.suppressed_by_cooldown);
    assert!(during_snooze.promoted_rule.is_none());

    // After 15 days, snooze expires and a fresh consistent observation can propose again.
    let after_snooze = record_observation(&mut dna, make_obs(t0 + Duration::days(15))).unwrap();
    assert!(!after_snooze.suppressed_by_cooldown);
    assert!(after_snooze.promoted_rule.is_some());
}
