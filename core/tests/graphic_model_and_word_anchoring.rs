//! Integration & Domain Validation Tests for `GFX-03` (`GraphicAsset`, 11-Type `GraphicParameterManifest`,
//! HyperFrames `data-composition-variables` Round-Trip, `.ugli/graphics/<id>/` Package Layout,
//! Word-Anchored `MediaOverlay` V4 8-Mutation Ripple Projection & `POC 9` Studio Zero-Churn Serialization).

use chrono::Utc;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::PathBuf};
use ugli_core::{
    cutlist::CutList,
    model::{
        SourceId,
        graphic::{
            AlphaChannelMode, CachedGraphicRender, GraphicAsset, GraphicEnumOption, GraphicKind,
            GraphicParameterManifest, GraphicParameterSpec, GraphicParameterType,
            GraphicRenderState, GraphicSourceFormat, GraphicsEngineId,
        },
        overlay::{
            CutawayMode, GraphicAnchor, MediaOverlay, OverlayFrameStyle, OverlayKind,
            ResolvedOverlayStatus,
        },
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        sequence::SequenceInstance,
        source::{Fingerprint, Source},
        speed::{ClipSpeedSegment, SpeedAudioMode},
        word::{Sentence, Word},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-gfx03-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_source(order: u32, name: &str, dur_sec: i64) -> Source {
    let duration = Time(dur_sec * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order,
        path: PathBuf::from(format!("/tmp/{name}")),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: Utc::now(),
            duration,
        },
        duration,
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
    }
}

#[test]
fn all_11_parameter_types_validate_roundtrip_hyperframes_html_and_persist_package_layout() {
    let tmp = TempDir::new();
    let src_logo = make_source(0, "logo.png", 4);
    let src_logo_id = src_logo.id.as_uuid().to_string();

    let manifest = GraphicParameterManifest {
        schema_version: 1,
        parameters: vec![
            GraphicParameterSpec {
                id: "title".into(),
                label: "Card Title".into(),
                param_type: GraphicParameterType::String,
                value: json!("Revenue Growth"),
                default: Some(json!("Metric")),
                group: Some("Content".into()),
                max_length: Some(48),
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "amount".into(),
                label: "Target Value".into(),
                param_type: GraphicParameterType::Number,
                value: json!(300),
                default: Some(json!(100)),
                group: Some("Content".into()),
                max_length: None,
                min: Some(-1000.0),
                max: Some(1_000_000.0),
                step: Some(1.0),
                unit: Some("%".into()),
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "accentColor".into(),
                label: "Accent Color".into(),
                param_type: GraphicParameterType::Color,
                value: json!("#FF5500"),
                default: Some(json!("#FF5500")),
                group: Some("Style".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "showSparkle".into(),
                label: "Show Sparkle".into(),
                param_type: GraphicParameterType::Boolean,
                value: json!(true),
                default: Some(json!(false)),
                group: Some("Style".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "fontFamily".into(),
                label: "Font".into(),
                param_type: GraphicParameterType::Font,
                value: json!("Space Grotesk"),
                default: Some(json!("Inter")),
                group: Some("Style".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec!["Inter".into(), "Space Grotesk".into(), "Anton".into()],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "theme".into(),
                label: "Theme".into(),
                param_type: GraphicParameterType::Enum,
                value: json!("obsidian_glass"),
                default: Some(json!("obsidian_glass")),
                group: Some("Style".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![
                    GraphicEnumOption {
                        value: "obsidian_glass".into(),
                        label: "Obsidian Glass".into(),
                    },
                    GraphicEnumOption {
                        value: "pith_light".into(),
                        label: "Warm Pith".into(),
                    },
                ],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "logoAsset".into(),
                label: "Logo Image".into(),
                param_type: GraphicParameterType::AssetRef,
                value: json!(src_logo_id),
                default: None,
                group: Some("Media".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec!["image".into()],
                optional: true,
            },
            GraphicParameterSpec {
                id: "badgeAnchor".into(),
                label: "Badge Anchor".into(),
                param_type: GraphicParameterType::Point2d,
                value: json!({ "x": 0.5, "y": 0.28 }),
                default: Some(json!({ "x": 0.5, "y": 0.5 })),
                group: Some("Layout".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "cardScale".into(),
                label: "Card Scale".into(),
                param_type: GraphicParameterType::Scale,
                value: json!(1.15),
                default: Some(json!(1.0)),
                group: Some("Layout".into()),
                max_length: None,
                min: Some(0.5),
                max: Some(2.0),
                step: Some(0.05),
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "holdSeconds".into(),
                label: "Hold Duration".into(),
                param_type: GraphicParameterType::DurationS,
                value: json!(3.2),
                default: Some(json!(3.0)),
                group: Some("Timing".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: Some("s".into()),
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "animSpeed".into(),
                label: "Animation Speed".into(),
                param_type: GraphicParameterType::SpeedMultiplier,
                value: json!(1.25),
                default: Some(json!(1.0)),
                group: Some("Timing".into()),
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: Some("x".into()),
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
        ],
    };
    manifest
        .validate(std::slice::from_ref(&src_logo))
        .expect("all 11 parameter types must validate");

    // Verify `--strict-variables` parity on `apply_parameter_patch`: rejects unknown keys, non-OFL fonts, traversal asset_ref, bad hex
    let mut patched = manifest.clone();
    assert!(
        patched
            .apply_parameter_patch(
                json!({ "undeclaredField": 42 }).as_object().unwrap(),
                std::slice::from_ref(&src_logo)
            )
            .is_err()
    );
    assert!(
        patched
            .apply_parameter_patch(
                json!({ "fontFamily": "Comic Sans Nonexistent" })
                    .as_object()
                    .unwrap(),
                std::slice::from_ref(&src_logo)
            )
            .is_err()
    );
    assert!(
        patched
            .apply_parameter_patch(
                json!({ "logoAsset": "../../etc/passwd" })
                    .as_object()
                    .unwrap(),
                std::slice::from_ref(&src_logo)
            )
            .is_err()
    );
    assert!(
        patched
            .apply_parameter_patch(
                json!({ "accentColor": "not-a-hex" }).as_object().unwrap(),
                std::slice::from_ref(&src_logo)
            )
            .is_err()
    );
    assert_eq!(patched, manifest, "failed patches must not mutate manifest");

    assert!(
        patched
            .apply_parameter_patch(
                json!({ "amount": 450, "accentColor": "#FBE8C2" })
                    .as_object()
                    .unwrap(),
                std::slice::from_ref(&src_logo)
            )
            .unwrap()
    );

    // Round-trip `data-composition-variables` injection & extraction on HyperFrames HTML
    let base_html = r#"<!DOCTYPE html><html><body data-width="1080" data-height="1920"><div id="card"></div></body></html>"#;
    let injected_html = patched.inject_into_hyperframes_html(base_html).unwrap();
    let parsed_back = GraphicParameterManifest::from_hyperframes_html(&injected_html).unwrap();
    assert_eq!(parsed_back.parameters.len(), 11);
    assert_eq!(parsed_back.to_runtime_variables_map()["amount"], json!(450));
    assert_eq!(
        parsed_back.to_runtime_variables_map()["accentColor"],
        json!("#FBE8C2")
    );

    // Verify `.ugli/graphics/<id>/` package on-disk directory & revision persistence + path-traversal block
    let asset = GraphicAsset {
        id: "gfx_01j9counter".into(),
        name: "Revenue Growth Counter".into(),
        kind: GraphicKind::OverlayTransparent,
        engine: GraphicsEngineId::Hyperframes,
        engine_version: "0.10.18".into(),
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_dir_rel: "graphics/gfx_01j9counter/src".into(),
        entry_file: "index.html".into(),
        template_id: Some("hf.metric_counter_card".into()),
        manifest: patched,
        approved_asset_refs: vec![src_logo_id],
        font_families: vec!["Space Grotesk".into()],
        width: 1080,
        height: 1920,
        fps_num: 30,
        fps_den: 1,
        duration_ms: 3200,
        frame_count: 96,
        alpha_mode: AlphaChannelMode::StraightAlpha,
        source_revision: 1,
        render_status: GraphicRenderState::DraftReady,
        draft_artifact: Some(CachedGraphicRender {
            cache_key: "blake3_0123456789abcdef".into(),
            rel_path: "graphics/gfx_01j9counter/renders/draft_0123456789abcdef.webm".into(),
            source_revision: 1,
            width: 540,
            height: 960,
        }),
        final_artifact: None,
        preview_frames_rel: vec![
            "graphics/gfx_01j9counter/renders/stills/t10.png".into(),
            "graphics/gfx_01j9counter/renders/stills/t50.png".into(),
            "graphics/gfx_01j9counter/renders/stills/t85.png".into(),
        ],
        diagnostics: vec![],
    };
    asset
        .validate(std::slice::from_ref(&src_logo))
        .expect("valid GraphicAsset");

    let mut bad_files = BTreeMap::new();
    bad_files.insert("../../evil.js".into(), "alert(1)".into());
    assert!(asset.write_source_files(&tmp.path, &bad_files).is_err());

    let mut binary_disallowed = BTreeMap::new();
    binary_disallowed.insert("payload.exe".into(), "MZ".into());
    assert!(
        asset
            .write_source_files(&tmp.path, &binary_disallowed)
            .is_err()
    );

    let mut good_files = BTreeMap::new();
    good_files.insert("index.html".into(), injected_html);
    good_files.insert("styles.css".into(), "#card { color: #FF5500; }".into());
    let src_dir = asset
        .write_source_files(&tmp.path, &good_files)
        .expect("write validated graphic source files");
    assert!(src_dir.join("index.html").is_file());
    assert!(
        tmp.path
            .join("graphics/gfx_01j9counter/manifest.json")
            .is_file()
    );
    assert!(
        tmp.path
            .join("graphics/gfx_01j9counter/revisions/rev_0001.json")
            .is_file()
    );
}

#[test]
fn word_and_source_anchored_media_overlay_v4_ripples_across_cuts_splits_speed_reorders_and_poc9_studio_compat()
 {
    // 1. `POC 9` Studio zero-churn backward-compatibility check:
    //    An existing `.ugli` Project JSON (without `graphicAssets` or `MediaOverlay` V4 fields)
    //    must deserialize cleanly AND re-serialize without injecting empty/default V4 keys!
    let mut legacy_proj = Project::with_canvas(
        "Studio Existing Project".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src_a = make_source(0, "clip_a.mp4", 10);
    let src_b = make_source(1, "clip_b.mp4", 10);
    let sid_a = src_a.id;
    let sid_b = src_b.id;
    let sid_a_str = sid_a.as_uuid().to_string();
    let sid_b_str = sid_b.as_uuid().to_string();
    legacy_proj.add_source(src_a).unwrap();
    legacy_proj.add_source(src_b).unwrap();
    legacy_proj.media_overlays.push(MediaOverlay {
        id: "ovl-legacy-1".into(),
        source_id: sid_a_str.clone(),
        asset_path: "/tmp/broll.mp4".into(),
        instance_id: None,
        kind: OverlayKind::Cutaway,
        start_flicks: FLICKS_PER_SECOND,
        end_flicks: 3 * FLICKS_PER_SECOND,
        track_index: 0,
        source_offset_flicks: 0,
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
        corner_radius: 0.0,
        shadow_opacity: 0.0,
        opacity: 1.0,
        fade_ms: 200,
        mute_overlay_audio: true,
        cutaway_mode: CutawayMode::Overlay,
        frame_style: OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject: false,
        graphic_asset_id: None,
        anchor: GraphicAnchor::default(),
        scale: 1.0,
        rotation_deg: 0.0,
        source_in_ms: 0,
        source_out_ms: None,
        z_index: 0,
    });
    let serialized_legacy: Value = serde_json::to_value(&legacy_proj).unwrap();
    assert!(
        serialized_legacy.get("graphicAssets").is_none(),
        "POC 9: empty graphicAssets must be omitted on serialize"
    );
    let ovl_json = &serialized_legacy["mediaOverlays"][0];
    for omitted_v4_key in [
        "graphicAssetId",
        "anchor",
        "scale",
        "rotationDeg",
        "sourceInMs",
        "sourceOutMs",
        "zIndex",
    ] {
        assert!(
            ovl_json.get(omitted_v4_key).is_none(),
            "POC 9: default MediaOverlay V4 field `{omitted_v4_key}` must not pollute legacy Studio JSON"
        );
    }
    let roundtripped: Project = serde_json::from_value(serialized_legacy).unwrap();
    assert_eq!(roundtripped, legacy_proj);

    // 2. Build a 2-clip project (`clip_a` 10s + `clip_b` 10s) with spoken words and a `GraphicAsset`
    let mut doc = Document::empty(legacy_proj);
    doc.cuts = CutList::new(doc.project.sources()).unwrap();
    let w0 = Word::new(
        "Intro".into(),
        TimeRange::new(Time(500 * 705_600), Time(1_000 * 705_600)).unwrap(),
        sid_a,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    let w1_revenue = Word::new(
        "300%".into(),
        TimeRange::new(Time(6_000 * 705_600), Time(6_600 * 705_600)).unwrap(),
        sid_a,
        PieceAddress {
            source_order: 0,
            index: 1,
        },
    );
    let w2_clip_b = Word::new(
        "Pipeline".into(),
        TimeRange::new(Time(2_000 * 705_600), Time(2_700 * 705_600)).unwrap(),
        sid_b,
        PieceAddress {
            source_order: 1,
            index: 0,
        },
    );
    let w1_id_str = w1_revenue.word_id();
    let w2_id_str = w2_clip_b.word_id();
    doc.words = vec![w0, w1_revenue, w2_clip_b];
    doc.sentences = vec![
        Sentence::from_words(1, &doc.words, 0, 2).unwrap(),
        Sentence::from_words(2, &doc.words, 2, 3).unwrap(),
    ];

    doc.project.graphic_assets.push(GraphicAsset {
        id: "gfx_counter".into(),
        name: "300% Counter".into(),
        kind: GraphicKind::OverlayTransparent,
        engine: GraphicsEngineId::Hyperframes,
        engine_version: "0.10.18".into(),
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_dir_rel: "graphics/gfx_counter/src".into(),
        entry_file: "index.html".into(),
        template_id: Some("hf.metric_counter_card".into()),
        manifest: GraphicParameterManifest::default(),
        approved_asset_refs: vec![],
        font_families: vec![],
        width: 1080,
        height: 1920,
        fps_num: 30,
        fps_den: 1,
        duration_ms: 3000,
        frame_count: 90,
        alpha_mode: AlphaChannelMode::StraightAlpha,
        source_revision: 1,
        render_status: GraphicRenderState::DraftReady,
        draft_artifact: None,
        final_artifact: None,
        preview_frames_rel: vec![],
        diagnostics: vec![],
    });

    // Place Copy #1 anchored to `w1_revenue` (`6000 ms` on `clip_a`, `offset_ms: -150`)
    // and Copy #2 anchored to `w2_clip_b` (`2000 ms` on `clip_b`, edited time initially `12000 ms`)
    let ovl_word_a = MediaOverlay {
        id: "ovl-gfx-a".into(),
        source_id: sid_a_str.clone(),
        asset_path: String::new(),
        instance_id: None,
        kind: OverlayKind::FloatingCard,
        start_flicks: 0,
        end_flicks: 3 * FLICKS_PER_SECOND,
        track_index: 1,
        source_offset_flicks: 0,
        x: 0.1,
        y: 0.2,
        width: 0.8,
        height: 0.3,
        corner_radius: 0.0,
        shadow_opacity: 0.0,
        opacity: 1.0,
        fade_ms: 150,
        mute_overlay_audio: true,
        cutaway_mode: CutawayMode::Overlay,
        frame_style: OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject: false,
        graphic_asset_id: Some("gfx_counter".into()),
        anchor: GraphicAnchor::TranscriptWord {
            source_id: Some(sid_a_str.clone()),
            word_id: Some(w1_id_str.clone()),
            word_index: Some(1),
            offset_ms: -150,
        },
        scale: 0.9,
        rotation_deg: -4.0,
        source_in_ms: 200,
        source_out_ms: Some(2600),
        z_index: 10,
    };
    let ovl_word_b = MediaOverlay {
        id: "ovl-gfx-b".into(),
        source_id: sid_b_str.clone(),
        asset_path: String::new(),
        instance_id: None,
        kind: OverlayKind::FloatingCard,
        start_flicks: 0,
        end_flicks: 3 * FLICKS_PER_SECOND,
        track_index: 1,
        source_offset_flicks: 0,
        x: 0.1,
        y: 0.2,
        width: 0.8,
        height: 0.3,
        corner_radius: 0.0,
        shadow_opacity: 0.0,
        opacity: 1.0,
        fade_ms: 150,
        mute_overlay_audio: true,
        cutaway_mode: CutawayMode::Overlay,
        frame_style: OverlayFrameStyle::None,
        ken_burns: None,
        behind_subject: false,
        graphic_asset_id: Some("gfx_counter".into()),
        anchor: GraphicAnchor::TranscriptWord {
            source_id: Some(sid_b_str.clone()),
            word_id: Some(w2_id_str),
            word_index: None,
            offset_ms: 0,
        },
        scale: 1.0,
        rotation_deg: 0.0,
        source_in_ms: 0,
        source_out_ms: None,
        z_index: 20,
    };
    doc.project.media_overlays.push(ovl_word_a);
    doc.project.media_overlays.push(ovl_word_b);
    doc.validate()
        .expect("project with 2 placements sharing 1 GraphicAsset must validate");

    // Baseline resolution before edits:
    // - `ovl_word_a`: word at `6000 ms` + `-150 ms` = `5850 ms`, trimmed `2600 - 200 = 2400 ms` -> `[5850, 8250)`
    // - `ovl_word_b`: `clip_a` (10_000 ms) + `2000 ms` = `12_000 ms`, `3000 ms` -> `[12000, 15000)`
    let res_a0 =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(res_a0.status, ResolvedOverlayStatus::Active);
    assert_eq!((res_a0.start_ms, res_a0.end_ms), (5850, 8250));
    assert_eq!(res_a0.effective_source_in_ms, 200);

    let res_b0 =
        doc.project.media_overlays[2].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!((res_b0.start_ms, res_b0.end_ms), (12_000, 15_000));

    let ctx = ToolContext::default();

    // Mutation #3 (Split `clip_a` at `4000 ms` via canonical `split_clip` tool): must NOT alter edited timestamps!
    tools::execute_with_context(
        &mut doc,
        0,
        "split_clip",
        &json!({ "sourceId": sid_a_str, "atMs": 4000 }),
        &ctx,
    )
    .expect("split_clip at 4000ms");
    let res_after_split =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(
        (res_after_split.start_ms, res_after_split.end_ms),
        (5850, 8250)
    );

    // Mutation #4 (Ripple-delete `2000 ms` silence `[1500..3500 ms]` from `clip_a` via `cut_by_time`):
    // BOTH `ovl_word_a` and `ovl_word_b` must automatically shift backward by `-2000 ms` with 0 source_revision change!
    tools::execute_with_context(
        &mut doc,
        1,
        "cut_by_time",
        &json!({ "sourceId": sid_a_str, "startMs": 1500, "endMs": 3500 }),
        &ctx,
    )
    .expect("cut_by_time silence [1500..3500]");

    let res_a_cut =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(
        (res_a_cut.start_ms, res_a_cut.end_ms),
        (3850, 6250),
        "Word-anchored graphic must ripple backward by exact 2000 ms cut delta"
    );
    let res_b_cut =
        doc.project.media_overlays[2].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!((res_b_cut.start_ms, res_b_cut.end_ms), (10_000, 13_000));
    assert_eq!(doc.project.graphic_assets[0].source_revision, 1);

    // Mutation #5 (Apply `2.0x` playback speed across `clip_a` `[0..10_000 ms]`):
    // `clip_a`'s kept `8000 ms` now takes `4000 ms` on the rendered clock (`w1_revenue` at `4000 ms / 2 = 2000 ms` -> `2000 - 150 = 1850 ms`),
    // while the graphic itself continues playing at crisp `1.0x` duration (`2400 ms` -> `[1850, 4250)`)!
    doc.project.speed_segments.push(ClipSpeedSegment {
        id: "spd-a-2x".into(),
        source_id: sid_a_str.clone(),
        start_flicks: 0,
        end_flicks: 10 * FLICKS_PER_SECOND,
        rate: 2.0,
        audio_mode: SpeedAudioMode::PitchPreserved,
        ramp_ms: 0,
    });
    let res_a_speed =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(
        (res_a_speed.start_ms, res_a_speed.end_ms),
        (1850, 4250),
        "Speed ramp shifts anchor start on rendered clock while keeping graphic at crisp 1.0x duration"
    );
    doc.project.speed_segments.clear();

    // Mutation #6 (Reorder video clips via `SequenceInstance` so `clip_b` plays BEFORE `clip_a`):
    // `ovl_word_b` follows `clip_b` to `2000 ms`, and `ovl_word_a` follows `clip_a` to `10_000 + 3850 = 13_850 ms`!
    doc.project.sequence_instances = vec![
        SequenceInstance {
            id: "inst-b-first".into(),
            source_id: sid_b,
            start_flicks: 0,
            end_flicks: 10 * FLICKS_PER_SECOND,
            role: None,
            label: None,
        },
        SequenceInstance {
            id: "inst-a-second".into(),
            source_id: sid_a,
            start_flicks: 0,
            end_flicks: 10 * FLICKS_PER_SECOND,
            role: None,
            label: None,
        },
    ];
    let res_b_reordered =
        doc.project.media_overlays[2].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    let res_a_reordered =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(
        (res_b_reordered.start_ms, res_b_reordered.end_ms),
        (2000, 5000)
    );
    assert_eq!(
        (res_a_reordered.start_ms, res_a_reordered.end_ms),
        (13_850, 16_250)
    );

    // Mutation #4b (Delete the anchored word `w1_revenue` `[5800..6800 ms]` itself):
    // Placement must cleanly mute to `ResolvedOverlayStatus::AnchorCut` rather than flashing over the wrong sentence!
    tools::execute_with_context(
        &mut doc,
        2,
        "cut_by_time",
        &json!({ "sourceId": sid_a_str, "startMs": 5800, "endMs": 6800 }),
        &ctx,
    )
    .expect("cut_by_time anchored word [5800..6800]");
    let res_a_muted =
        doc.project.media_overlays[1].resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
    assert_eq!(res_a_muted.status, ResolvedOverlayStatus::AnchorCut);

    // 3. Verify Undo/Redo snapshot & validation rollback on unknown `graphicAssetId` via `update_media_overlay`
    assert!(
        tools::execute_with_context(
            &mut doc,
            3,
            "update_media_overlay",
            &json!({
                "id": "ovl-gfx-a",
                "graphicAssetId": "gfx_nonexistent"
            }),
            &ctx,
        )
        .is_err(),
        "Dangling graphicAssetId must fail validation and roll back"
    );
    assert_eq!(
        doc.project.media_overlays[1].graphic_asset_id.as_deref(),
        Some("gfx_counter")
    );

    tools::execute_with_context(
        &mut doc,
        3,
        "update_media_overlay",
        &json!({
            "id": "ovl-gfx-a",
            "scale": 1.35,
            "rotationDeg": 12.5,
            "zIndex": 30
        }),
        &ctx,
    )
    .expect("zero-regen V4 transform update");
    assert_eq!(doc.project.media_overlays[1].scale, 1.35);
    assert_eq!(doc.project.media_overlays[1].rotation_deg, 12.5);
    assert_eq!(doc.project.media_overlays[1].z_index, 30);
    assert_eq!(doc.project.graphic_assets[0].source_revision, 1);
}

#[test]
fn ffmpeg_export_renders_word_anchored_overlay_at_rippled_timestamp_mutes_anchor_cut_and_hardens_entities_symlinks_and_revert_domain()
 {
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use ugli_core::{
        export::runner::{MovieExportRequest, probe_best_h264_encoder, run_movie_export},
        media::{
            locate::{MediaTools, platform_exe_name},
            matting_onnx::extract_rgb24_frame_at_sec,
        },
    };

    let tmp = TempDir::new();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let app_res = manifest_dir.join("../resources");
    let tools = MediaTools::locate(&app_res, None).unwrap_or_else(|_| {
        let ff_name = platform_exe_name("ffmpeg");
        let fp_name = platform_exe_name("ffprobe");
        let path_var = std::env::var_os("PATH").unwrap();
        for dir in std::env::split_paths(&path_var) {
            let ff = dir.join(&ff_name);
            let fp = dir.join(&fp_name);
            if ff.is_file() && fp.is_file() {
                return MediaTools {
                    ffmpeg: ff,
                    ffprobe: fp,
                };
            }
        }
        panic!("ffmpeg/ffprobe required");
    });

    // 1. HTML entity round-trip test with `&quot;`, `&`, `<`, `>`, and `'`
    let tricky_title = "R&D &quot;Growth&quot; <3 '26";
    let mut ent_manifest = GraphicParameterManifest {
        schema_version: 1,
        parameters: vec![
            GraphicParameterSpec {
                id: "title".into(),
                label: "Title".into(),
                param_type: GraphicParameterType::String,
                value: json!(tricky_title),
                default: None,
                group: None,
                max_length: Some(120),
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: false,
            },
            GraphicParameterSpec {
                id: "logo".into(),
                label: "Logo".into(),
                param_type: GraphicParameterType::AssetRef,
                value: json!("assets/logo.png"),
                default: None,
                group: None,
                max_length: None,
                min: None,
                max: None,
                step: None,
                unit: None,
                allowed_fonts: vec![],
                options: vec![],
                accept_kinds: vec![],
                optional: true,
            },
        ],
    };
    let html_in = "<!DOCTYPE html><html><body></body></html>";
    let html_injected = ent_manifest.inject_into_hyperframes_html(html_in).unwrap();
    let parsed = GraphicParameterManifest::from_hyperframes_html(&html_injected)
        .expect("round-trip HTML entities without JSON corruption");
    assert_eq!(
        parsed.to_runtime_variables_map()["title"],
        json!(tricky_title)
    );

    // 2. Reject URI / Windows drive / POSIX absolute paths in `AssetRef` & `approved_asset_refs`
    for bad_ref in [
        "/etc/passwd",
        "C:/Windows/win.ini",
        "C:\\Windows\\win.ini",
        "file:/etc/passwd",
        "javascript:alert(1)",
        "data:text/plain,evil",
    ] {
        assert!(
            ent_manifest
                .apply_parameter_patch(json!({ "logo": bad_ref }).as_object().unwrap(), &[])
                .is_err(),
            "AssetRef must reject `{bad_ref}`"
        );
    }

    let mut bad_gfx = GraphicAsset {
        id: "gfx_sec_test".into(),
        name: "Sec Test".into(),
        kind: GraphicKind::OverlayTransparent,
        engine: GraphicsEngineId::Hyperframes,
        engine_version: "0.10.18".into(),
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_dir_rel: "graphics/gfx_sec_test/src".into(),
        entry_file: "index.html".into(),
        template_id: None,
        manifest: GraphicParameterManifest::default(),
        approved_asset_refs: vec!["file:/etc/passwd".into()],
        font_families: vec![],
        width: 1080,
        height: 1920,
        fps_num: 30,
        fps_den: 1,
        duration_ms: 1000,
        frame_count: 30,
        alpha_mode: AlphaChannelMode::StraightAlpha,
        source_revision: 1,
        render_status: GraphicRenderState::Unrendered,
        draft_artifact: None,
        final_artifact: None,
        preview_frames_rel: vec![],
        diagnostics: vec![],
    };
    assert!(bad_gfx.validate(&[]).is_err());
    bad_gfx.approved_asset_refs.clear();
    bad_gfx.validate(&[]).unwrap();

    // Symlink defense inside `.ugli/graphics/<id>/`
    #[cfg(unix)]
    {
        let pkg_dir = tmp.path.join("sym_pkg.ugli");
        let gfx_src_parent = pkg_dir.join("graphics/gfx_sec_test");
        fs::create_dir_all(&gfx_src_parent).unwrap();
        let outside = tmp.path.join("outside_secret");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, gfx_src_parent.join("src")).unwrap();
        let mut files = BTreeMap::new();
        files.insert("index.html".into(), "<html></html>".into());
        assert!(
            bad_gfx.write_source_files(&pkg_dir, &files).is_err(),
            "write_source_files must refuse to traverse symlinked src/ dir"
        );
    }

    // 3. End-to-end FFmpeg `run_movie_export` on a `TranscriptWord`-anchored bright `#FF5500` overlay:
    //    - Base dark blue `2.4s` clip (`#101420`)
    //    - Spoken word `"300%"` at `[1.40s .. 1.90s]`
    //    - Cut `[0.20s .. 0.80s]` (`600 ms` silence cut) -> word ripples to `[0.80s .. 1.30s]`!
    let base_mp4 = tmp.path.join("base_dark.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let st = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x101420:s=360x640:r=30:d=2.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:sample_rate=48000:duration=2.4",
            "-c:v",
            &enc.codec,
        ])
        .args(enc.extra_args.iter().map(String::as_str))
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(&base_mp4)
        .status()
        .unwrap();
    assert!(st.success());

    // Bright Pulp `#FF5500` PNG badge overlay
    let badge_png = tmp.path.join("pulp_badge.png");
    let mut img = image::RgbaImage::new(120, 120);
    for px in img.pixels_mut() {
        *px = image::Rgba([255, 85, 0, 255]);
    }
    img.save(&badge_png).unwrap();

    let probed = tools.probe(&base_mp4, 0).unwrap();
    let mut proj = Project::with_canvas(
        "GFX-03 E2E Anchor Render".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = probed.source;
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    proj.add_source(src).unwrap();
    let mut doc = Document::empty(proj);
    doc.cuts = CutList::new(doc.project.sources()).unwrap();
    let word_300 = Word::new(
        "300%".into(),
        TimeRange::new(Time(1_400 * 705_600), Time(1_900 * 705_600)).unwrap(),
        sid,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    let wid_str = word_300.word_id();
    doc.words = vec![word_300];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, 1).unwrap()];

    // Verify `revert_domain(domains: ["graphicAssets"])` AND `add_media_overlay` without `assetPath`
    let ctx = ToolContext::default();
    // Revision 0 -> 1 captures Baseline snapshot at rev 0 (where `graphic_assets` is empty)
    tools::execute_with_context(
        &mut doc,
        0,
        "set_captions_enabled",
        &json!({ "enabled": true }),
        &ctx,
    )
    .unwrap();
    doc.project.graphic_assets.push(bad_gfx.clone());
    tools::execute_with_context(
        &mut doc,
        1,
        "add_media_overlay",
        &json!({
            "id": "ovl-no-assetpath",
            "sourceId": sid_str,
            "graphicAssetId": "gfx_sec_test",
            "startMs": 0,
            "endMs": 600
        }),
        &ctx,
    )
    .expect("add_media_overlay with graphicAssetId and omitted assetPath");
    tools::execute_with_context(
        &mut doc,
        2,
        "delete_media_overlay",
        &json!({ "id": "ovl-no-assetpath" }),
        &ctx,
    )
    .unwrap();

    tools::execute_with_context(
        &mut doc,
        3,
        "revert_domain",
        &json!({
            "targetRevision": 0,
            "domains": ["graphicAssets"]
        }),
        &ctx,
    )
    .expect("revert_domain on graphicAssets");
    assert!(doc.project.graphic_assets.is_empty());

    // Place word-anchored `#FF5500` badge (`600 ms` duration, `fadeMs: 0`, centered at `[0.25..0.75, 0.25..0.75]`)
    tools::execute_with_context(
        &mut doc,
        4,
        "add_media_overlay",
        &json!({
            "id": "ovl-word-pulp",
            "sourceId": sid_str,
            "assetPath": badge_png.to_string_lossy(),
            "startMs": 0,
            "endMs": 600,
            "fadeMs": 0,
            "x": 0.25,
            "y": 0.25,
            "width": 0.5,
            "height": 0.5,
            "anchor": {
                "mode": "transcript_word",
                "wordId": wid_str,
                "offsetMs": 0
            }
        }),
        &ctx,
    )
    .expect("add word-anchored overlay");

    // Cut `[200..800 ms]` (`600 ms` cut) -> word `"300%"` shifts from `1400 ms` to `800 ms` (`[0.80s .. 1.40s]`)!
    tools::execute_with_context(
        &mut doc,
        3,
        "cut_by_time",
        &json!({ "sourceId": sid_str, "startMs": 200, "endMs": 800 }),
        &ctx,
    )
    .expect("cut silence [200..800]");

    let out_rippled = tmp.path.join("rippled_word_anchor.mp4");
    run_movie_export(
        &doc,
        4,
        &tools,
        &MovieExportRequest {
            path: out_rippled.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export word-anchored overlay");

    // Sample center pixel `(90, 160)` on `180x320` decoded frames at `0.30s` (before word) and `1.05s` (rippled word `[0.80..1.40s]`):
    let frame_early =
        extract_rgb24_frame_at_sec(&out_rippled, 0.30, 180, 320, &tools.ffmpeg).unwrap();
    let frame_at_word =
        extract_rgb24_frame_at_sec(&out_rippled, 1.05, 180, 320, &tools.ffmpeg).unwrap();
    let center_idx = (160usize * 180usize + 90usize) * 3;
    assert!(
        frame_early[center_idx] < 60,
        "At t=0.30s (before anchored word), center pixel must remain dark base clip, got R={}",
        frame_early[center_idx]
    );
    assert!(
        frame_at_word[center_idx] > 200 && frame_at_word[center_idx + 2] < 50,
        "At t=1.05s (rippled word window [0.80..1.40s]), center pixel must show bright Pulp #FF5500 overlay, got RGB=({}, {}, {})",
        frame_at_word[center_idx],
        frame_at_word[center_idx + 1],
        frame_at_word[center_idx + 2]
    );

    // Now cut `[1300..2000 ms]` deleting the anchored word itself -> export must cleanly MUTE (`AnchorCut`)!
    tools::execute_with_context(
        &mut doc,
        4,
        "cut_by_time",
        &json!({ "sourceId": sid_str, "startMs": 1300, "endMs": 2000 }),
        &ctx,
    )
    .expect("cut anchored word");
    let out_muted = tmp.path.join("muted_anchor_cut.mp4");
    run_movie_export(
        &doc,
        5,
        &tools,
        &MovieExportRequest {
            path: out_muted.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export with AnchorCut muted overlay");
    let frame_muted =
        extract_rgb24_frame_at_sec(&out_muted, 0.40, 180, 320, &tools.ffmpeg).unwrap();
    assert!(
        frame_muted[center_idx] < 60,
        "When anchored word is cut (AnchorCut), overlay must stay muted across export, got R={}",
        frame_muted[center_idx]
    );
}
