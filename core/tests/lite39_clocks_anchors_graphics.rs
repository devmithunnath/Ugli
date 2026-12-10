//! Integration & regression tests for `LITE-39` (`Ugli Core 1.1.0`):
//! - `#19` & `#38`: Read-only MCP calls record usage in `<package>/ai_usage.json` sidecar with zero
//!   `snapshots/` churn, and `meta.json` stamps `ugli_core::release_version()`.
//! - `#26` & `#37`: `add_zoom`, `update_zoom`, and `apply_video_effect` support `clock: "edited" | "source"`
//!   (defaulting to `"edited"` in Ugli Core), allow subtle `1.02..4.0` scales, hold peak across `40%+` of
//!   short zooms (`0.30` ease cap), and report `editedRangeMs` + `sourceRangeMs` in `get_editing_brief`.
//! - `#31`: `add_audio_clip` `music_beat` falls back to `project.music_track`, `visual_element` auto-detects
//!   `TimedText` / `MediaOverlay` / `GraphicAsset` IDs when `elementKind` is omitted, and missing targets
//!   fail cleanly at creation time.
//! - `#27`, `#28`, `#29`, `#30`: `TimedText` `xNorm`/`yNorm` round-trip + `fontSize`/`alignment`/nested `style`
//!   and single-word non-breaking auto-shrink, `placement: { startMs, endMs }` without nested `anchor`;
//!   zero `@uglistudio`/`ugli.app` brand leak + `StepBadge` subtitle + 9:16 2-column `VsComparisonCard`;
//!   `place_sticker` & `add_media_overlay(assetId: "sticker.*" | "icon.*")`.
//! - `#4`, `#5`, `#18`, `#20`, `#36`: `DepthHero` crown anchor candidates, `dryRun: true` `cap.depth_hero`
//!   fallback warning, `subject_framing`/`caption_layout` parity, `trim_cut` duration-note sync,
//!   sentence-boundary caption cues, and `set_caption_style(fontSize)`.

mod common;

use cosmic_text::SwashCache;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Mutex};
use ugli_core::{
    agent_server::{McpProfile, call_tool_for_profile},
    captions::{
        self,
        depth_hero::{DepthHeroPlacement, plan_and_rasterize_depth_hero_word},
    },
    media::{
        face_onnx::FaceBBox,
        matting_onnx::{MattingBackend, PersonMatteResult},
    },
    model::{
        animation::{
            AnimationLayoutContext, AnimationPlacement, AnimationTemplateId,
            AnimationTemplateParams, Primitive, build_animation_template_with_params,
        },
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::{Project, ProjectCanvas},
        timed_text::{TimedText, TimedTextStyle},
        zoom::evaluate_zoom_at,
    },
    project::{self, Document},
    render::timed_text::render_timed_text_card_rgba,
    settings::paths::set_lite_active_project_file_override,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools,
    typography::build_isolated_font_system,
};
use uuid::Uuid;

static ACTIVE_LOCK: Mutex<()> = Mutex::new(());

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&p).expect("create temp test dir");
        Self(p)
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call_lite_json(name: &str, arguments: Value) -> Result<Value, String> {
    let resp = call_tool_for_profile(
        &json!({
            "name": name,
            "arguments": arguments,
        }),
        McpProfile::Lite,
    )?;
    let txt = resp["content"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("missing text content in {resp}"))?;
    serde_json::from_str(txt).map_err(|e| format!("invalid JSON `{txt}`: {e}"))
}

fn build_cut_reel_doc(name: &str) -> (Document, String) {
    let src = common::source(0, 16 * FLICKS_PER_SECOND);
    let sid_str = src.id.as_uuid().to_string();
    let mut proj = Project::new(name.to_owned(), "default".into());
    proj.set_canvas(ProjectCanvas::Vertical9x16);
    proj.add_source(src.clone()).expect("add source");
    let mut doc = Document::empty(proj);

    let srt = "1\n00:00:00,200 --> 00:00:00,900\nLook at the camera.\n\n\
               2\n00:00:04,100 --> 00:00:06,500\nDon't look at yourself while speaking.\n\n\
               3\n00:00:08,000 --> 00:00:11,500\nRaise your laptop to clean eye level!\n";
    tools::execute_on_document(
        &mut doc,
        1,
        "import_subtitles",
        &json!({
            "content": srt,
            "format": "srt",
            "clock": "source",
            "replaceTranscript": true
        }),
    )
    .expect("import subtitles");

    // Approved 3.0s cut at 1.0s..4.0s on source -> edited timeline shifts by -3.0s after 1.0s!
    let mut cut = Cut::new(
        src.id,
        TimeRange::new(Time(FLICKS_PER_SECOND), Time(4 * FLICKS_PER_SECOND)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    cut.note = Some("3.00s pause".into());
    let cid = cut.id;
    doc.cuts.add(cut).expect("add cut");
    doc.cuts
        .set_status(cid, CutStatus::Approved)
        .expect("approve cut");
    (doc, sid_str)
}

#[test]
fn lite39_readonly_sidecar_no_snapshot_churn_and_release_version_meta() {
    let _g = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDirGuard::new("lite39-sidecar");
    set_lite_active_project_file_override(Some(tmp.0.join("active.json")));

    let pkg = tmp.0.join("readonly_test.ugli");
    let (doc, _) = build_cut_reel_doc("Readonly Sidecar");
    project::save(&pkg, &doc).expect("save project");
    let pkg_str = pkg.to_string_lossy().into_owned();

    // `#38`: `meta.json` inside snapshot stamps `ugli_core::release_version()`.
    let snap_dirs_before: Vec<PathBuf> = fs::read_dir(pkg.join("snapshots"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    assert_eq!(snap_dirs_before.len(), 1);
    let meta_bytes = fs::read(snap_dirs_before[0].join("meta.json")).expect("read meta.json");
    let meta_json: Value = serde_json::from_slice(&meta_bytes).unwrap();
    assert_eq!(
        meta_json["data"]["engine_version"].as_str(),
        Some(ugli_core::release_version()),
        "meta.json must stamp release_version()"
    );
    let current_before = fs::read_to_string(pkg.join("CURRENT")).unwrap();

    // `#19`: Run multiple read-only MCP calls — zero new snapshot directories may be minted!
    let _ = call_lite_json("get_editing_brief", json!({ "project": pkg_str })).unwrap();
    let _ = call_lite_json(
        "get_transcript",
        json!({ "project": pkg_str, "detail": "sentences" }),
    )
    .unwrap();
    let _ = call_lite_json(
        "run_qa_and_physics",
        json!({ "project": pkg_str, "autoRepair": false, "runPhysics": false }),
    )
    .unwrap();

    let snap_dirs_after: Vec<PathBuf> = fs::read_dir(pkg.join("snapshots"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    let current_after = fs::read_to_string(pkg.join("CURRENT")).unwrap();
    assert_eq!(
        snap_dirs_after, snap_dirs_before,
        "Read-only MCP calls must not create new snapshot generations"
    );
    assert_eq!(
        current_after, current_before,
        "CURRENT pointer must not change on read-only MCP calls"
    );
    assert!(
        pkg.join("ai_usage.json").is_file(),
        "AI usage must persist in ai_usage.json sidecar"
    );
    let reloaded = project::read_committed(&pkg).unwrap();
    assert_eq!(reloaded.captions.agent_revision, 0);
    assert!(
        reloaded.project.ai_usage.total_calls >= 3,
        "Expected sidecar usage merged on load, got {}",
        reloaded.project.ai_usage.total_calls
    );
}

#[test]
fn lite39_edited_clock_zoom_vfx_peak_hold_and_trim_cut_note_refresh() {
    let _g = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDirGuard::new("lite39-clocks");
    set_lite_active_project_file_override(Some(tmp.0.join("active.json")));

    let pkg = tmp.0.join("clock_reel.ugli");
    let (doc, sid_str) = build_cut_reel_doc("Edited Clock Reel");
    let cut_id = doc.cuts.all().next().unwrap().id.as_uuid().to_string();
    project::save(&pkg, &doc).expect("save project");
    let pkg_str = pkg.to_string_lossy().into_owned();

    // `#26` & `#37`: Edited `[5000, 6000]` after a `3.0s` cut at `1.0..4.0s` must map to source `[8000, 9000]`!
    // Also tests subtle scale `1.06` (`< 1.1` previously rejected!) and `apply_video_effect` on edited clock.
    let edit_res = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                {
                    "op": "add_zoom",
                    "startMs": 5000.0,
                    "endMs": 6000.0,
                    "scale": 1.06,
                    "easeInMs": 360,
                    "easeOutMs": 360,
                    "focusX": 0.5,
                    "focusY": 0.4,
                    "label": "Subtle Punch"
                },
                {
                    "op": "apply_video_effect",
                    "effectId": "vfx.punch_zoom_blur",
                    "startMs": 5000.0,
                    "endMs": 5400.0,
                    "intensity": 0.45
                }
            ]
        }),
    )
    .expect("edited-clock zoom + vfx must succeed");
    assert_eq!(edit_res["revision"], 1);

    let committed = project::read_committed(&pkg).unwrap();
    assert_eq!(committed.project.zoom_sections.len(), 1);
    let z = &committed.project.zoom_sections[0];
    let zoom_id = z.id.clone();
    let z_src_start_ms = (z.start_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round();
    let z_src_end_ms = (z.end_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round();
    assert_eq!((z_src_start_ms, z_src_end_ms), (8000.0, 9000.0));

    // Verify `patch_element(target: "zoom")` without `startMs`/`endMs` succeeds when `clock: "edited"` is defaulted!
    let _ = call_lite_json(
        "patch_element",
        json!({
            "project": pkg_str,
            "target": "zoom",
            "id": zoom_id,
            "patch": { "scale": 1.08 }
        }),
    )
    .expect("patch zoom scale without startMs/endMs");
    let committed = project::read_committed(&pkg).unwrap();
    let z = &committed.project.zoom_sections[0];
    assert!((z.scale - 1.08).abs() < 1e-6);

    // Verify 0.30 ease cap holds full 1.08x peak across [8300ms..8700ms] (40% of 1.0s zoom!).
    for probe_ms in [8310_i64, 8500, 8690] {
        let vp = evaluate_zoom_at(
            &committed.project.zoom_sections,
            &sid_str,
            probe_ms * (FLICKS_PER_SECOND / 1000),
        );
        assert!(
            (vp.scale - 1.08).abs() < 1e-6,
            "Expected full 1.08x peak hold at {probe_ms}ms, got {}",
            vp.scale
        );
    }

    let vfx = &committed.project.clip_vfx_stacks[0];
    let vfx_s_ms = (vfx.start_flicks.unwrap() as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round();
    let vfx_e_ms = (vfx.end_flicks.unwrap() as f64 * 1000.0 / FLICKS_PER_SECOND as f64).round();
    assert_eq!((vfx_s_ms, vfx_e_ms), (8000.0, 8400.0));

    // `get_editing_brief` reports both `editedRangeMs` and `sourceRangeMs`.
    let brief = call_lite_json("get_editing_brief", json!({ "project": pkg_str })).unwrap();
    assert_eq!(
        brief["layers"]["zooms"][0]["editedRangeMs"],
        json!([5000, 6000])
    );
    assert_eq!(
        brief["layers"]["zooms"][0]["sourceRangeMs"],
        json!([8000, 9000])
    );
    assert_eq!(
        brief["layers"]["clipVfxStacks"][0]["editedRangeMs"],
        json!([5000, 5400])
    );

    // Out-of-bounds edited zoom rejects cleanly without mutating.
    let oob_err = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                { "op": "add_zoom", "startMs": 22000.0, "endMs": 24000.0, "scale": 1.2 }
            ]
        }),
    )
    .expect_err("out-of-bounds edited zoom must fail");
    assert!(
        oob_err.contains("falls outside playable edited clips"),
        "got: {oob_err}"
    );

    // `#20`: `trim_cut` refreshes leading duration note (`"3.00s pause"` -> `"1.80s pause"`).
    let _ = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                { "op": "trim_cut", "cutId": cut_id, "startMs": 1200.0, "endMs": 3000.0 }
            ]
        }),
    )
    .expect("trim_cut");
    let after_trim = project::read_committed(&pkg).unwrap();
    let trimmed_note = after_trim
        .cuts
        .all()
        .next()
        .unwrap()
        .note
        .as_deref()
        .unwrap_or("");
    assert_eq!(trimmed_note, "1.80s pause");
}

#[test]
fn lite39_audio_anchors_timed_text_style_stickers_placement_and_native_templates() {
    let _g = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDirGuard::new("lite39-anchors-gfx");
    set_lite_active_project_file_override(Some(tmp.0.join("active.json")));

    let pkg = tmp.0.join("anchors_gfx.ugli");
    let (doc, _) = build_cut_reel_doc("Anchors & Graphics");
    project::save(&pkg, &doc).expect("save project");
    let pkg_str = pkg.to_string_lossy().into_owned();

    // `#31`: Missing music track at creation time must fail clearly instead of creating a dead 0ms orphan.
    let no_music_err = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                {
                    "op": "add_audio_clip",
                    "kind": "sfx",
                    "assetId": "sfx_whoosh",
                    "anchor": { "kind": "music_beat", "beatIndex": 4 }
                }
            ]
        }),
    )
    .expect_err("music_beat without music must fail");
    assert!(
        no_music_err.contains("no active music track"),
        "got: {no_music_err}"
    );

    // Now set background music via `set_music_track` (not `audio_clips`), add a `TimedText` with
    // `fontSize` + `alignment`, place a sticker & icon via `assetId`, and anchor 2 SFX clips!
    let _ = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                {
                    "op": "set_music_track",
                    "libraryId": "upbeat_creator",
                    "baseGainDb": -18.0
                },
                {
                    "op": "upsert_timed_text",
                    "id": "hook_headline",
                    "text": "EYE LEVEL",
                    "startMs": 1500,
                    "endMs": 3500,
                    "xNorm": 0.5,
                    "yNorm": 0.22,
                    "width": 0.72,
                    "fontSize": 64,
                    "alignment": "right"
                },
                {
                    "op": "place_sticker",
                    "assetId": "sticker.check_badge",
                    "startMs": 1500,
                    "xNorm": 0.82,
                    "yNorm": 0.22
                },
                {
                    "op": "add_media_overlay",
                    "assetId": "icon.zap",
                    "colorHex": "#FF5500",
                    "startMs": 3200,
                    "endMs": 4800,
                    "xNorm": 0.20,
                    "yNorm": 0.22
                },
                {
                    "op": "set_caption_style",
                    "viralPreset": "cap.pop_bounce",
                    "fontSize": 46
                }
            ]
        }),
    )
    .expect("music track + timed text + stickers + caption fontSize");

    // Anchor SFX to `music_beat` (backed by `project.music_track`!) AND `visual_element` (omitting `elementKind`!).
    let _ = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                {
                    "op": "add_audio_clip",
                    "id": "sfx-beat",
                    "kind": "sfx",
                    "assetId": "sfx_whoosh",
                    "anchor": { "kind": "music_beat", "beatIndex": 4 }
                },
                {
                    "op": "add_audio_clip",
                    "id": "sfx-tt",
                    "kind": "sfx",
                    "assetId": "sfx_pop_soft",
                    "anchor": { "kind": "visual_element", "elementId": "hook_headline" }
                }
            ]
        }),
    )
    .expect("music_beat + visual_element SFX anchors must resolve");

    let brief1 = call_lite_json("get_editing_brief", json!({ "project": pkg_str })).unwrap();
    let tt_brief = &brief1["layers"]["timedTexts"][0];
    assert_eq!(tt_brief["xNorm"], json!(0.5));
    assert_eq!(tt_brief["fontSize"], json!(64.0));
    assert_eq!(tt_brief["alignment"], json!("right"));

    let audio_clips = brief1["layers"]["audioClips"].as_array().unwrap();
    assert_eq!(
        audio_clips.len(),
        2,
        "both anchored SFX clips must resolve (not auto-hide)"
    );
    assert!(audio_clips[0]["rangeMs"][0].as_i64().unwrap() >= 0);

    // `#27`: `patch_element(target: "timed_text")` with nested `style` & `xNorm` preserves exact center (zero `-0.5 * width` drift!).
    let _ = call_lite_json(
        "patch_element",
        json!({
            "project": pkg_str,
            "target": "timed_text",
            "id": "hook_headline",
            "patch": {
                "xNorm": 0.5,
                "style": {
                    "fontSize": 54,
                    "alignment": "left"
                }
            }
        }),
    )
    .expect("patch timed_text nested style");

    let doc_after = project::read_committed(&pkg).unwrap();
    assert_eq!(doc_after.captions.style.font_size_px, Some(46.0));
    let tt = &doc_after.project.timed_texts[0];
    assert_eq!(tt.style.size, 54.0);
    assert_eq!(
        tt.style.alignment,
        ugli_core::model::timed_text::TextAlignment::Left
    );
    assert!(
        ((tt.x + 0.5 * tt.width) - 0.5).abs() < 1e-6,
        "xNorm=0.5 must stay centered without -0.5*width drift: x={}, w={}",
        tt.x,
        tt.width
    );
    assert_eq!(doc_after.project.media_overlays.len(), 2);
    // Strict SandboxPolicy read validation must permit materialized `catalog_icons` & `sticker_png_fallback` assets during export!
    let strict_sbx = ugli_core::tools::security::SandboxPolicy::from_env_or_os(true);
    for ov in &doc_after.project.media_overlays {
        strict_sbx
            .validate_read_path(&ov.asset_path)
            .unwrap_or_else(|e| {
                panic!(
                    "overlay asset `{}` must pass strict SandboxPolicy: {e}",
                    ov.asset_path
                )
            });
    }

    // `#28`: `manage_motion_graphics` accepts `placement: { startMs, endMs }` without nested `anchor`,
    // and `patch_element(target: "motion_graphic")` updates `startMs`/`endMs` cleanly!
    let created_mg = call_lite_json(
        "manage_motion_graphics",
        json!({
            "project": pkg_str,
            "action": "create_from_template",
            "templateId": "native.social_cta_endcard",
            "parameters": {
                "title": "Follow for Tech Tips",
                "subtitle": "New breakdown every Tuesday"
            },
            "placement": {
                "startMs": 6000,
                "endMs": 9200,
                "xNorm": 0.5,
                "yNorm": 0.48
            }
        }),
    )
    .expect("create_from_template with flat placement.{startMs, endMs}");
    assert_eq!(created_mg["resolvedTimelineRangeMs"], json!([6000, 9200]));
    let pid = created_mg["placementId"].as_str().unwrap().to_owned();

    let _ = call_lite_json(
        "patch_element",
        json!({
            "project": pkg_str,
            "target": "motion_graphic",
            "id": pid,
            "patch": { "startMs": 6500, "endMs": 10000 }
        }),
    )
    .expect("patch motion_graphic startMs/endMs");
    let doc_mg = project::read_committed(&pkg).unwrap();
    let mg_ovl = doc_mg
        .project
        .media_overlays
        .iter()
        .find(|o| o.id == pid)
        .unwrap();
    let win = mg_ovl.resolve_edited_window_ms(&doc_mg.project, &doc_mg.cuts, &doc_mg.words);
    assert_eq!((win.start_ms, win.end_ms), (6500, 10000));

    // `#29`: Native templates audit — zero `@uglistudio`/`ugli.app` brand leak, `StepBadge` subtitle,
    // and 9:16 2-column `VsComparisonCard` + header!
    let ctx_9x16 = AnimationLayoutContext {
        is_vertical_9x16: true,
        captions_enabled: true,
        captions_at_bottom: true,
        placement: AnimationPlacement::Auto,
    };
    let cta_scene = build_animation_template_with_params(
        AnimationTemplateId::SocialCtaEndcard,
        "Follow for More",
        1.0,
        ctx_9x16,
        AnimationTemplateParams {
            subtitle: Some("Save this tip"),
            handle: Some(""),
            ..Default::default()
        },
    );
    assert!(
        !cta_scene
            .layers
            .iter()
            .any(|l| l.text.contains("ugli") || l.name == "CTA Handle"),
        "Empty handle must not leak ugli.app/@uglistudio: {:?}",
        cta_scene.layers
    );
    assert!(
        cta_scene.layers.iter().any(|l| l.text == "Save this tip"),
        "SocialCtaEndcard must render subtitle independently"
    );

    let step_scene = build_animation_template_with_params(
        AnimationTemplateId::StepBadge,
        "STEP 1",
        1.0,
        ctx_9x16,
        AnimationTemplateParams {
            subtitle: Some("Raise camera to eye level"),
            ..Default::default()
        },
    );
    assert!(
        step_scene
            .layers
            .iter()
            .any(|l| l.text == "Raise camera to eye level"),
        "StepBadge must render subtitle"
    );

    let vs_scene = build_animation_template_with_params(
        AnimationTemplateId::VsComparisonCard,
        "CAMERA ANGLE",
        1.0,
        ctx_9x16,
        AnimationTemplateParams {
            left_label: Some("BAD"),
            left_text: Some("Laptop on desk"),
            right_label: Some("GOOD"),
            right_text: Some("Eye-level stand"),
            ..Default::default()
        },
    );
    assert!(
        vs_scene.layers.iter().any(|l| l.text == "CAMERA ANGLE"),
        "VsComparisonCard must render distinct title header"
    );
    let pills: Vec<_> = vs_scene
        .layers
        .iter()
        .filter(|l| l.kind == Primitive::Pill)
        .collect();
    assert_eq!(pills.len(), 2);
    let l_rest = pills[0].keys.iter().find(|k| k.opacity > 0.5).unwrap();
    let r_rest = pills[1].keys.iter().find(|k| k.opacity > 0.5).unwrap();
    assert!(
        l_rest.x < 0.40 && r_rest.x > 0.60 && (l_rest.y - r_rest.y).abs() < 1e-6,
        "9:16 VsComparisonCard must lay out 2 side-by-side columns: left=({}, {}), right=({}, {})",
        l_rest.x,
        l_rest.y,
        r_rest.x,
        r_rest.y
    );
}

#[test]
fn lite39_single_word_never_wraps_mid_word_sentence_cues_and_depth_hero_crown_placement() {
    // `#27`: Single word at large fontSize in a narrow card auto-shrinks to 1 line instead of breaking mid-word.
    let mut font_sys = build_isolated_font_system(None, &[]).expect("font system");
    let mut swash = SwashCache::new();
    let tt = TimedText {
        id: Uuid::now_v7().to_string(),
        source_id: Uuid::now_v7().to_string(),
        start_flicks: 0,
        end_flicks: FLICKS_PER_SECOND,
        edited_start_flicks: Some(0),
        edited_end_flicks: Some(FLICKS_PER_SECOND),
        text: "UNBELIEVABLE".into(),
        x: 0.30,
        y: 0.20,
        width: 0.40,
        style: TimedTextStyle {
            size: 150.0,
            ..TimedTextStyle::default()
        },
        ..TimedText::default()
    };
    let card = render_timed_text_card_rgba(&mut font_sys, &mut swash, &tt, 1080, 1920, None)
        .expect("rasterize single-word TimedText");
    assert_eq!(
        card.metrics.line_count, 1,
        "Single word must auto-shrink onto 1 line instead of wrapping mid-word, got {} lines",
        card.metrics.line_count
    );

    // `#36`: Sentence-ending punctuation breaks 3-word viral caption cues cleanly.
    let (mut doc, _) = build_cut_reel_doc("Sentence Cues");
    doc.captions.enabled = true;
    doc.captions.style.max_words_per_cue = Some(3);
    // Merge cue 1 & cue 2 closer together in time (`0.2..1.0s` and `1.05..2.8s`) without a cut between them
    let only_cid = doc.cuts.all().next().unwrap().id;
    doc.cuts.remove(only_cid).unwrap();
    tools::execute_on_document(
        &mut doc,
        1,
        "import_subtitles",
        &json!({
            "content": "1\n00:00:00,200 --> 00:00:01,800\nLook at the camera. Don't look down.\n",
            "format": "srt",
            "clock": "source",
            "replaceTranscript": true
        }),
    )
    .unwrap();
    let built_cues = captions::cues(&doc);
    for cue in &built_cues {
        let joined = cue.lines.join(" ");
        assert!(
            !(joined.contains("camera.") && joined.contains("Don't")),
            "Cue must break at terminal sentence period instead of merging across sentences: `{joined}`"
        );
    }

    // `#18`: `plan_and_rasterize_depth_hero_word` places a tall 4-letter word (`"NEXT"`) behind
    // an AmbientBlur speaker silhouette (`face.y = 0.29, height = 0.28`) via crown candidates.
    let cw = 540u32;
    let ch = 960u32;
    let face = FaceBBox {
        x: 0.32,
        y: 0.29,
        width: 0.36,
        height: 0.28,
    };
    let mut alpha = vec![0u8; (cw * ch) as usize];
    for y in 0..ch {
        let ny = y as f64 / ch as f64;
        for x in 0..cw {
            let nx = x as f64 / cw as f64;
            // Head ellipse centered at (0.50, 0.42), r=(0.20, 0.16) + wide shoulders below y=0.52
            let in_head = ((nx - 0.50) / 0.20).powi(2) + ((ny - 0.42) / 0.16).powi(2) <= 1.0;
            let in_shoulders = (0.50..=0.81).contains(&ny) && (0.14..=0.86).contains(&nx);
            if in_head || in_shoulders {
                alpha[(y * cw + x) as usize] = 255;
            }
        }
    }
    let matte = PersonMatteResult {
        width: cw,
        height: ch,
        alpha_mask: alpha,
        foreground_coverage_ratio: 0.32,
        backend: MattingBackend::YuNetGuidedPortraitMatte,
        face_bbox: Some(face),
        subject_bbox: Some(FaceBBox {
            x: 0.14,
            y: 0.26,
            width: 0.72,
            height: 0.55,
        }),
    };
    let placement = plan_and_rasterize_depth_hero_word(
        &mut font_sys,
        &mut swash,
        &["next"],
        cw,
        ch,
        [255, 230, 0, 242],
        &matte,
    )
    .expect("plan depth hero");
    assert!(
        matches!(placement, DepthHeroPlacement::BehindSpeaker { .. }),
        "Expected BehindSpeaker placement for 4-letter word on AmbientBlur portrait shot, got {placement:?}"
    );
}
