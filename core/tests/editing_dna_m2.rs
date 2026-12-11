//! M2 Verification Suite:
//! - Passive Export-Diff Learning (`ai_baseline -> final_export`), weighted signals, exclusion guard
//! - Zero-Token Reference Style Extractor (`extract_style_profile` & UniFFI extract+save)
//! - Direct Rust-Enforced Edit Defaults across all builders with strict explicit-argument precedence
use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    audio::library::AudioClipKind,
    memory::{
        BrandKitPatch, EXPORT_SHIPPED_WEIGHT, EditingDnaStore, MotionPlacement,
        PLAYBOOK_REELS_9X16_ID, ProjectStyleContext, ProjectStyleOverride, SfxIntensity,
        StructuredPreferences, analyze_export_diff, editing_dna_extract_and_save_playbook_json,
        extract_style_profile, observe_project_export_diff, set_editing_dna_dir_override,
        upsert_playbook,
    },
    model::{
        SourceId,
        audio_mix::{AudioEndMode, AudioTrackClip},
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        transition::{ClipTransition, TransitionKind},
        word::{Sentence, Word},
        zoom::{ZoomEasing, ZoomOrigin, ZoomSection},
    },
    project::{Document, save},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

struct DnaDirGuard;
impl Drop for DnaDirGuard {
    fn drop(&mut self) {
        set_editing_dna_dir_override(None);
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-dna-m2-{label}-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_reel_doc(name: &str) -> (Document, SourceId) {
    let mut project =
        Project::with_canvas(name.into(), "default".into(), ProjectCanvas::Vertical9x16);
    let sid = SourceId::new();
    let dur = Time(20 * FLICKS_PER_SECOND);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("m2-source.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 4096,
                modified_at: Utc::now(),
                duration: dur,
            },
            duration: dur,
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1080,
            height: 1920,
            display_width: 1080,
            display_height: 1920,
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
    (Document::empty(project), sid)
}

#[test]
fn passive_export_diff_learning_captures_baseline_emits_weighted_deltas_and_respects_exclusion() {
    let dir = temp_dir("observer");
    let store = EditingDnaStore::open(Some(&dir)).unwrap();
    store
        .transact(|dna| {
            dna.learning_enabled = true;
            Ok(())
        })
        .unwrap();

    // Run 2 distinct projects through AI baseline -> manual creator tweak -> export.
    let mut last_receipt = None;
    for idx in 1..=2 {
        let (mut doc, sid) = build_reel_doc(&format!("Reel {idx}"));
        let sid_str = sid.as_uuid().to_string();
        let ctx = ToolContext::default();

        // 1. AI pass commits via apply_project_edits -> captures `ai_baseline` automatically!
        let ai_out = execute_with_context(
            &mut doc,
            0,
            "apply_project_edits",
            &json!({
                "expectedRevision": 0,
                "label": "AI First Draft",
                "operations": [
                    { "op": "set_voice_polish", "enabled": true, "targetLufs": -14.0 },
                    { "op": "apply_filter_preset", "sourceId": sid_str, "presetId": "clean_studio", "intensity": 1.0 },
                    { "op": "set_captions_enabled", "enabled": true },
                    { "op": "set_caption_style", "style": { "preset": "clean", "maxWordsPerCue": 5 } }
                ]
            }),
            &ctx,
        )
        .unwrap();
        assert!(ai_out.mutated);

        // Add music bed and baseline snapshot representing AI pass with -14 dB music.
        doc.project.audio_clips.push(AudioTrackClip {
            id: "music-1".into(),
            library_id: None,
            asset_path: "/tmp/music.wav".into(),
            title: "Music".into(),
            kind: AudioClipKind::Music,
            start_flicks: 0,
            end_flicks: 15 * FLICKS_PER_SECOND,
            source_offset_flicks: 0,
            gain_db: -14.0,
            ducking_db: -12.0,
            fade_in_ms: 500,
            fade_out_ms: 800,
            loop_to_fit: true,
            muted: false,
            anchor: None,
            label: None,
            end_mode: AudioEndMode::Fade,
            ..Default::default()
        });
        doc.project.ai_baseline = Some(ugli_core::memory::AiBaselineSnapshot::capture(&doc, 1));

        // 2. Creator manually tweaks music gain down to -21 dB and changes captions to 3 words.
        doc.project.audio_clips[0].gain_db = -21.0;
        doc.captions.style.max_words_per_cue = Some(3);
        doc.project.voice_polish.target_lufs = -16.0;

        // Verify pure diff emits weighted signals (`EXPORT_SHIPPED_WEIGHT = 3.0`).
        let style_ctx = ProjectStyleContext::from_project(&doc.project, false);
        let raw_deltas = analyze_export_diff(
            doc.project.ai_baseline.as_ref().unwrap(),
            &doc,
            &style_ctx,
            EXPORT_SHIPPED_WEIGHT,
            None,
        );
        assert!(
            raw_deltas
                .iter()
                .any(|s| s.preference_key == "default_music_gain_db" && s.weight == 3.0)
        );
        assert!(
            raw_deltas
                .iter()
                .any(|s| s.preference_key == "caption_max_words")
        );
        assert!(
            raw_deltas
                .iter()
                .any(|s| s.preference_key == "voice_target_lufs")
        );

        let receipt = observe_project_export_diff(&store, &doc, false, true).unwrap();
        assert!(!receipt.skipped_excluded);
        assert!(!receipt.skipped_disabled);
        assert!(receipt.signals_emitted >= 3);
        if idx == 1 {
            // Anti-overfitting: 1 single video MUST NOT promote suggestions yet!
            assert!(receipt.new_pending_suggestions.is_empty());
        }
        last_receipt = Some(receipt);
    }

    // After 2nd distinct project export, PendingSuggestions are promoted!
    let r2 = last_receipt.unwrap();
    assert!(
        r2.new_pending_suggestions
            .iter()
            .any(|r| r.preference_key == "default_music_gain_db"
                && r.scope_playbook_id == PLAYBOOK_REELS_9X16_ID),
        "2nd consistent project export should promote music gain suggestion"
    );

    // 3. "Just for this video" (`exclude_from_learning: true`) skips emission completely!
    let (mut excluded_doc, _) = build_reel_doc("Excluded Reel");
    excluded_doc.project.ai_baseline = Some(ugli_core::memory::AiBaselineSnapshot::capture(
        &excluded_doc,
        1,
    ));
    excluded_doc.project.project_style_override = Some(ProjectStyleOverride {
        exclude_from_learning: true,
        ..Default::default()
    });
    excluded_doc.captions.enabled = true;
    let ex_receipt = observe_project_export_diff(&store, &excluded_doc, false, true).unwrap();
    assert!(ex_receipt.skipped_excluded);
    assert_eq!(ex_receipt.signals_emitted, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zero_token_reference_style_extractor_measures_real_editing_dna_from_saved_projects() {
    let dir = temp_dir("extractor");
    let mut paths = Vec::new();

    for idx in 1..=2 {
        let (mut doc, sid) = build_reel_doc(&format!("Finished Reel {idx}"));
        let sid_str = sid.as_uuid().to_string();

        // Add two sentences with a 420ms kept inter-sentence pause.
        let piece = PieceAddress {
            source_order: 0,
            index: 0,
        };
        let w1 = Word::new(
            "Hello".into(),
            TimeRange::new(Time(FLICKS_PER_SECOND), Time(2 * FLICKS_PER_SECOND)).unwrap(),
            sid,
            piece,
        );
        let w2 = Word::new(
            "world".into(),
            TimeRange::new(
                Time(2 * FLICKS_PER_SECOND + 420 * (FLICKS_PER_SECOND / 1000)),
                Time(3 * FLICKS_PER_SECOND),
            )
            .unwrap(),
            sid,
            piece,
        );
        doc.words = vec![w1, w2];
        doc.sentences = vec![
            Sentence::from_words(1, &doc.words, 0, 1).unwrap(),
            Sentence::from_words(2, &doc.words, 1, 2).unwrap(),
        ];

        // Add a proposed cut then approve it, splitting the 20s clip into two ~9s clips so a seam exists.
        let cut = Cut::new(
            sid,
            TimeRange::new(Time(9 * FLICKS_PER_SECOND), Time(11 * FLICKS_PER_SECOND)).unwrap(),
            CutReason::Pause,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        let ids = doc.cuts.add(cut).unwrap();
        doc.cuts.set_status(ids[0], CutStatus::Approved).unwrap();

        // Transitions with J-cut lead-in.
        doc.project.transitions.push(ClipTransition {
            id: format!("tr-{idx}"),
            seam_index: 0,
            kind: TransitionKind::ZoomIn,
            duration_ms: 320,
            left_instance_id: None,
            right_instance_id: None,
            label: None,
            audio_lead_in_ms: 150,
            audio_trail_ms: 0,
            stinger_overlay_path: None,
            paired_sfx_id: None,
        });

        // Continuous-drift zoom.
        doc.project.zoom_sections.push(ZoomSection {
            id: format!("zm-{idx}"),
            source_id: sid_str.clone(),
            start_flicks: FLICKS_PER_SECOND,
            end_flicks: 5 * FLICKS_PER_SECOND,
            focus_x: 0.5,
            focus_y: 0.4,
            scale: 1.2,
            ease_in_ms: 300,
            ease_out_ms: 300,
            easing: ZoomEasing::EaseInOutCubic,
            follow_cursor: false,
            origin: ZoomOrigin::Agent,
            label: None,
            start_scale: Some(1.05),
            end_scale: Some(1.25),
            start_focus_x: None,
            start_focus_y: None,
            end_focus_x: None,
            end_focus_y: None,
        });

        // Kinetic captions.
        doc.captions.enabled = true;
        doc.captions.style.preset = "bold".into();
        doc.captions.style.position = "bottom".into();
        doc.captions.style.max_words_per_cue = Some(3);
        doc.captions.style.active_word_highlight = true;
        doc.captions.style.highlight_color = "#FF5500".into();
        doc.captions.style.highlight_style = "pill".into();

        // Color filter preset.
        let preset = ugli_core::model::color::find_filter_preset("clean_studio").unwrap();
        doc.project
            .color_grades
            .push(preset.to_color_grade(sid_str.clone(), 0.75));

        // Voice polish + Music bed + 2 SFX clips.
        doc.project.voice_polish.enabled = true;
        doc.project.voice_polish.target_lufs = -15.0;
        doc.project.audio_clips.push(AudioTrackClip {
            id: format!("mus-{idx}"),
            library_id: None,
            asset_path: "/tmp/bed.wav".into(),
            title: "Music Bed".into(),
            kind: AudioClipKind::Music,
            start_flicks: 0,
            end_flicks: 18 * FLICKS_PER_SECOND,
            source_offset_flicks: 0,
            gain_db: -20.0,
            ducking_db: -10.0,
            fade_in_ms: 600,
            fade_out_ms: 800,
            loop_to_fit: true,
            muted: false,
            anchor: None,
            label: None,
            end_mode: AudioEndMode::MusicalSting,
            ..Default::default()
        });
        for s_idx in 0..2 {
            doc.project.audio_clips.push(AudioTrackClip {
                id: format!("sfx-{idx}-{s_idx}"),
                library_id: None,
                asset_path: "/tmp/whoosh.wav".into(),
                title: "Whoosh".into(),
                kind: AudioClipKind::Sfx,
                start_flicks: (s_idx + 2) * FLICKS_PER_SECOND,
                end_flicks: (s_idx + 3) * FLICKS_PER_SECOND,
                source_offset_flicks: 0,
                gain_db: -8.0,
                ducking_db: 0.0,
                fade_in_ms: 0,
                fade_out_ms: 0,
                loop_to_fit: false,
                muted: false,
                anchor: None,
                label: None,
                end_mode: AudioEndMode::Fade,
                ..Default::default()
            });
        }

        let p = dir.join(format!("FinishedReel{idx}.ugli"));
        save(&p, &doc).unwrap();
        paths.push(p);
    }

    let path_refs: Vec<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
    let report = extract_style_profile(&path_refs, Some("My Viral Style")).unwrap();
    assert_eq!(report.metrics.projects_analyzed, 2);
    assert_eq!(report.playbook.id, "my_viral_style");
    assert_eq!(report.playbook.preferences.min_pause_keep_ms, Some(420));
    assert_eq!(
        report.playbook.preferences.preferred_transitions,
        Some(vec![TransitionKind::ZoomIn])
    );
    assert_eq!(report.playbook.preferences.default_transition_ms, Some(320));
    assert_eq!(report.playbook.preferences.j_cut_lead_in_ms, Some(150));
    assert_eq!(report.playbook.preferences.enable_auto_zooms, Some(true));
    assert_eq!(
        report.playbook.preferences.zoom_scale_range,
        Some([1.05, 1.25])
    );
    assert_eq!(
        report.playbook.preferences.prefer_continuous_drift,
        Some(true)
    );
    assert_eq!(
        report.playbook.preferences.caption_preset.as_deref(),
        Some("bold")
    );
    assert_eq!(report.playbook.preferences.caption_max_words, Some(3));
    assert_eq!(
        report
            .playbook
            .preferences
            .preferred_color_preset
            .as_deref(),
        Some("clean_studio")
    );
    assert_eq!(report.playbook.preferences.filter_intensity, Some(0.75));
    assert_eq!(report.playbook.preferences.voice_target_lufs, Some(-15.0));
    assert_eq!(
        report.playbook.preferences.default_music_gain_db,
        Some(-20.0)
    );
    assert_eq!(
        report.playbook.preferences.default_music_ducking_db,
        Some(-10.0)
    );
    assert_eq!(
        report.playbook.preferences.music_end_mode,
        Some(AudioEndMode::MusicalSting)
    );
    assert_eq!(
        report.playbook.preferences.sfx_intensity,
        Some(SfxIntensity::Punchy)
    );
    assert!(report.confidence_breakdown.contains_key("audio"));
    assert!(report.summary.contains("music -20.0 dB"));

    // UniFFI extract-and-save persists the new custom playbook directly into EditingDnaStore!
    let dna_dir = temp_dir("extractor-store");
    let saved_json = editing_dna_extract_and_save_playbook_json(
        Some(dna_dir.to_string_lossy().to_string()),
        paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        Some("My Viral Style".into()),
    )
    .unwrap();
    let val: serde_json::Value = serde_json::from_str(&saved_json).unwrap();
    assert_eq!(val["report"]["playbook"]["id"], "my_viral_style");
    assert!(
        val["dna"]["playbooks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "my_viral_style")
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dna_dir);
}

#[test]
fn rust_enforced_edit_defaults_inherit_dna_and_strictly_honor_explicit_overrides() {
    let dir = temp_dir("enforced-defaults");
    set_editing_dna_dir_override(Some(dir.clone()));
    let _guard = DnaDirGuard;

    let store = EditingDnaStore::open(Some(&dir)).unwrap();
    store
        .transact(|dna| {
            let patch: BrandKitPatch = serde_json::from_value(json!({
                "displayName": "Mithun",
                "roleOrTagline": "Founder · Ugli",
                "defaultCtaText": "Try Ugli today",
                "handleOrUrl": "@ugli",
                "primaryAccentHex": "#00AAFF"
            }))
            .unwrap();
            patch.apply_to(&mut dna.brand_kit)?;

            let mut reels = dna.playbook(PLAYBOOK_REELS_9X16_ID).unwrap().clone();
            reels.preferences = StructuredPreferences {
                default_music_gain_db: Some(-21.0),
                default_music_ducking_db: Some(-15.0),
                music_end_mode: Some(AudioEndMode::MusicalSting),
                caption_preset: Some("bold".into()),
                preferred_caption_position: Some("top".into()),
                caption_max_words: Some(3),
                active_word_highlight: Some(true),
                highlight_color_hex: Some("#00AAFF".into()),
                highlight_style: Some("pill".into()),
                preferred_color_preset: Some("warm_film".into()),
                filter_intensity: Some(0.7),
                voice_target_lufs: Some(-16.0),
                preferred_transitions: Some(vec![TransitionKind::ZoomIn]),
                default_transition_ms: Some(320),
                j_cut_lead_in_ms: Some(180),
                zoom_scale_range: Some([1.05, 1.28]),
                prefer_continuous_drift: Some(true),
                default_placement: Some(MotionPlacement::Top),
                prefer_behind_subject: Some(true),
                ..Default::default()
            };
            upsert_playbook(dna, reels)?;
            Ok(())
        })
        .unwrap();

    let (mut doc, sid) = build_reel_doc("Defaults Test Reel");
    let sid_str = sid.as_uuid().to_string();
    let ctx = ToolContext::default();

    // Split clip first so a seam exists for set_transition.
    execute_with_context(
        &mut doc,
        0,
        "split_clip",
        &json!({ "sourceId": sid_str, "atMs": 8000 }),
        &ctx,
    )
    .unwrap();

    // 1. add_audio_clip(kind: "music") with gainDb/duckingDb/endMode omitted inherits DNA!
    execute_with_context(
        &mut doc,
        1,
        "add_audio_clip",
        &json!({ "assetPath": "/tmp/bg.wav", "kind": "music", "title": "DNA Music" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.audio_clips[0].gain_db, -21.0);
    assert_eq!(doc.project.audio_clips[0].ducking_db, -15.0);
    assert_eq!(
        doc.project.audio_clips[0].end_mode,
        AudioEndMode::MusicalSting
    );

    // Explicit gainDb ALWAYS overrides learned DNA!
    execute_with_context(
        &mut doc,
        2,
        "add_audio_clip",
        &json!({ "assetPath": "/tmp/bg2.wav", "kind": "music", "title": "Explicit Music", "gainDb": -10.0, "endMode": "fade" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.audio_clips[1].gain_db, -10.0);
    assert_eq!(doc.project.audio_clips[1].end_mode, AudioEndMode::Fade);

    // 2. set_captions_enabled(true) inherits DNA caption style; explicit set_caption_style overrides!
    execute_with_context(
        &mut doc,
        3,
        "set_captions_enabled",
        &json!({ "enabled": true }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.captions.style.preset, "bold");
    assert_eq!(doc.captions.style.position, "top");
    assert_eq!(doc.captions.style.max_words_per_cue, Some(3));
    assert!(doc.captions.style.active_word_highlight);
    assert_eq!(doc.captions.style.highlight_color, "#00AAFF");
    assert_eq!(doc.captions.style.highlight_style, "pill");

    execute_with_context(
        &mut doc,
        4,
        "set_caption_style",
        &json!({ "style": { "preset": "clean" } }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.captions.style.preset, "clean");
    assert_eq!(doc.captions.style.max_words_per_cue, Some(3));

    // 3. apply_animation_template inherits Brand Kit displayName, role, handle, CTA, accent & placement!
    execute_with_context(
        &mut doc,
        5,
        "apply_animation_template",
        &json!({ "template": "lower_third", "sourceId": sid_str, "startMs": 500, "endMs": 3500 }),
        &ctx,
    )
    .unwrap();
    let lt = &doc.project.animations[0];
    assert!(lt.behind_subject);
    assert!(lt.scene.layers.iter().any(|l| l.text == "Mithun"));
    assert!(lt.scene.layers.iter().any(|l| l.text == "Founder · Ugli"));

    execute_with_context(
        &mut doc,
        6,
        "apply_animation_template",
        &json!({ "template": "social_cta_endcard", "sourceId": sid_str, "startMs": 14000, "endMs": 18000 }),
        &ctx,
    )
    .unwrap();
    let cta = &doc.project.animations[1];
    assert!(cta.scene.layers.iter().any(|l| l.text == "Try Ugli today"));
    assert!(cta.scene.layers.iter().any(|l| l.text == "@ugli"));

    // 4. set_voice_polish inherits targetLufs when omitted!
    execute_with_context(
        &mut doc,
        7,
        "set_voice_polish",
        &json!({ "enabled": true }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.voice_polish.target_lufs, -16.0);

    // 5. apply_filter_preset inherits presetId + intensity when omitted!
    execute_with_context(
        &mut doc,
        8,
        "apply_filter_preset",
        &json!({ "sourceId": sid_str }),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        doc.project.color_grades[0].preset_id.as_deref(),
        Some("warm_film")
    );
    assert!((doc.project.color_grades[0].intensity - 0.7).abs() < 1e-4);

    // 6. add_zoom inherits continuous drift zoomScaleRange when scale omitted!
    execute_with_context(
        &mut doc,
        9,
        "add_zoom",
        &json!({ "sourceId": sid_str, "startMs": 1000, "endMs": 4000, "focusX": 0.5, "focusY": 0.4 }),
        &ctx,
    )
    .unwrap();
    assert!((doc.project.zoom_sections[0].start_scale.unwrap() - 1.05).abs() < 1e-3);
    assert!((doc.project.zoom_sections[0].end_scale.unwrap() - 1.28).abs() < 1e-3);

    // 7. set_transition inherits kind, durationMs, and J-cut lead-in when omitted!
    execute_with_context(
        &mut doc,
        10,
        "set_transition",
        &json!({ "seamIndex": 0 }),
        &ctx,
    )
    .unwrap();
    assert_eq!(doc.project.transitions[0].kind, TransitionKind::ZoomIn);
    assert_eq!(doc.project.transitions[0].duration_ms, 320);
    assert_eq!(doc.project.transitions[0].audio_lead_in_ms, 180);

    let _ = std::fs::remove_dir_all(&dir);
}
