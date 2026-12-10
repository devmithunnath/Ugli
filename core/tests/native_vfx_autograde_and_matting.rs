//! Integration Verification Suite for `GFX-09`:
//! 1. 10-Frame Bit-Depth-Normalized LGPL `signalstats` Auto-Grade (zero GPL `eq`).
//! 2. Native `ClipVfxStack` Pixel VFX (`camera_shake`, `punch_zoom_blur`, `chromatic_aberration`,
//!    `film_grain`, `vignette`, `chroma_key`, `glitch_slice`) with keyframed `intensity`, LGPL FFmpeg
//!    export execution, atomic batch + Undo/Redo, and validation rollback.
//! 3. Extended `ClipTransition` (`circle_open`, `radial`, `smooth_up`) + alpha stinger overlay +
//!    synced CC0 whoosh SFX pairing (preserving Studio's 8-preset UniFFI slice).
//! 4. Cross-OS ONNX Speaker Segmentation (`MattingBackend::OnnxSegmentation` + `YuNetGuidedPortraitMatte`)
//!    and `behind_subject: true` depth compositing.

use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    agent_server::{call_tool, mcp_tools},
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::{
        face_onnx::FaceBBox,
        locate::MediaTools,
        matting_onnx::{
            MattingBackend, build_portrait_silhouette_matte, composite_behind_subject_rgb24,
            encode_minimal_portrait_matting_onnx, segment_person_alpha_rgb24,
        },
    },
    model::{
        color::{SignalStatsSample, compute_auto_grade_from_signalstats},
        project::{Project, ProjectCanvas},
        transition::{builtin_all_transition_presets, builtin_transition_presets},
        vfx::builtin_vfx_presets,
    },
    onnx_runtime::locate_onnxruntime_dylib,
    project::Document,
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-gfx09-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolve_media_tools() -> (MediaTools, PathBuf) {
    (
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
            .expect("FFmpeg and ffprobe on PATH"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources"),
    )
}

fn encode_test_clip(ffmpeg: &Path, dest: &Path, color_hex: &str, dur_sec: f64) {
    let enc = probe_best_h264_encoder(ffmpeg);
    let st = Command::new(ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=0x{color_hex}:s=360x640:r=30:d={dur_sec:.2}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=220:sample_rate=48000:duration={dur_sec:.2}"),
            "-c:v",
            &enc.codec,
        ])
        .args(enc.extra_args.iter().map(String::as_str))
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(dest)
        .status()
        .expect("encode test clip");
    assert!(st.success(), "ffmpeg failed encoding test clip");
}

#[test]
fn lgpl_signalstats_autograde_and_all_7_clip_vfx_render_undo_and_rollback() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let resources_parent = res_dir.parent().unwrap_or(&res_dir).to_path_buf();

    // 1. Verify bit-depth-normalized 8-bit vs 10-bit `signalstats` math produces identical normalized EV & zero GPL `eq`
    let dark_8bit = [SignalStatsSample {
        y_avg: 52.0,
        y_low: 20.0,
        y_high: 140.0,
        sat_avg: 18.0,
        u_avg: 138.0,
        v_avg: 120.0,
    }; 10];
    let dark_10bit = [SignalStatsSample {
        y_avg: 52.0 * 4.0,
        y_low: 20.0 * 4.0,
        y_high: 140.0 * 4.0,
        sat_avg: 18.0 * 4.0,
        u_avg: 138.0 * 4.0,
        v_avg: 120.0 * 4.0,
    }; 10];
    let rep8 = compute_auto_grade_from_signalstats("src-1".into(), &dark_8bit, 8, 1.0).unwrap();
    let rep10 = compute_auto_grade_from_signalstats("src-1".into(), &dark_10bit, 10, 1.0).unwrap();
    assert!(
        rep8.computed_grade.exposure > 0.25,
        "Dark clip must receive positive EV lift"
    );
    assert!(
        (rep8.computed_grade.exposure - rep10.computed_grade.exposure).abs() < 0.02,
        "8-bit ({}) and 10-bit ({}) normalized EV must match",
        rep8.computed_grade.exposure,
        rep10.computed_grade.exposure
    );
    assert!(
        rep8.computed_grade.temperature_k > 6550.0,
        "Blue-cast clip (U > neutral) must warm Kelvin above 6500K"
    );
    let lgpl_vf = rep8
        .computed_grade
        .ffmpeg_video_filter()
        .expect("non-empty grade filter");
    assert!(
        !lgpl_vf.contains("eq="),
        "Auto-grade filter MUST NEVER emit GPL `eq=`: {lgpl_vf}"
    );

    // 2. Build a 2-clip portrait project and run live 10-frame FFmpeg `auto_grade_clips`
    let clip_a = tmp.path().join("dark_take_a.mp4");
    let clip_b = tmp.path().join("green_take_b.mp4");
    encode_test_clip(&tools.ffmpeg, &clip_a, "22283A", 1.2);
    encode_test_clip(&tools.ffmpeg, &clip_b, "00FF00", 1.2);

    let probed_a = tools.probe(&clip_a, 0).unwrap();
    let probed_b = tools.probe(&clip_b, 1).unwrap();
    let mut project = Project::with_canvas(
        "GFX-09 Native VFX".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src_a = probed_a.source;
    let src_b = probed_b.source;
    let sid_a = src_a.id.as_uuid().to_string();
    let sid_b = src_b.id.as_uuid().to_string();
    project.add_source(src_a).unwrap();
    project.add_source(src_b).unwrap();
    let cuts = CutList::new(project.sources()).unwrap();
    let mut doc = Document::empty(project);
    doc.cuts = cuts;

    let ctx = ToolContext {
        cache_root: Some(tmp.path()),
        resources: Some(&resources_parent),
        ..Default::default()
    };

    let ag_out = tools::execute_with_context(
        &mut doc,
        0,
        "auto_grade_clips",
        &json!({ "scope": "single", "sourceId": sid_a, "strength": 0.9 }),
        &ctx,
    )
    .expect("auto_grade_clips via bundled LGPL signalstats");
    assert!(ag_out.mutated);
    assert_eq!(doc.project.color_grades.len(), 1);
    assert!(doc.project.color_grades[0].exposure > 0.1);

    // 3. Validation rollback on invalid VFX arguments (non-monotonic keyframes & intensity > 1.0)
    let snapshot_before_bad = doc.project.clone();
    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "manage_clip_vfx",
            &json!({
                "action": "set",
                "sourceId": sid_a,
                "effects": [{
                    "kind": "camera_shake",
                    "intensity": 0.5,
                    "keyframes": [
                        { "offsetMs": 500, "intensity": 0.8 },
                        { "offsetMs": 200, "intensity": 0.2 }
                    ]
                }]
            }),
            &ctx,
        )
        .is_err(),
        "Non-monotonic VFX keyframes must roll back"
    );
    assert_eq!(doc.project, snapshot_before_bad);

    // 4. Apply all 7 `ClipVfxStack` pixel VFX + extended `circle_open` transition + synced CC0 whoosh SFX
    //    in one atomic `apply_project_edits` batch, verify Undo/Redo, and render real MP4!
    assert_eq!(builtin_vfx_presets().len(), 7);
    assert_eq!(
        builtin_transition_presets().len(),
        8,
        "macOS Studio UniFFI slice must stay 8"
    );
    assert_eq!(builtin_all_transition_presets().len(), 11);

    let batch_out = tools::execute_with_context(
        &mut doc,
        1,
        "apply_project_edits",
        &json!({
            "expectedRevision": 1,
            "operations": [
                {
                    "op": "set_clip_vfx",
                    "id": "vfx-stack-a",
                    "sourceId": sid_a,
                    "effects": [
                        {
                            "kind": "camera_shake",
                            "intensity": 0.4,
                            "keyframes": [
                                { "offsetMs": 0, "intensity": 0.8 },
                                { "offsetMs": 600, "intensity": 0.1 }
                            ]
                        },
                        { "kind": "punch_zoom_blur", "intensity": 0.35 },
                        { "kind": "chromatic_aberration", "intensity": 0.35 },
                        { "kind": "film_grain", "intensity": 0.25 },
                        { "kind": "vignette", "intensity": 0.35 },
                        { "kind": "glitch_slice", "intensity": 0.45 }
                    ]
                },
                {
                    "op": "set_clip_vfx",
                    "id": "vfx-stack-b",
                    "sourceId": sid_b,
                    "effects": [
                        { "kind": "chroma_key", "keyColorHex": "#00FF00", "similarity": 0.25, "blend": 0.08 }
                    ]
                },
                {
                    "op": "set_transition",
                    "seamIndex": 0,
                    "kind": "circle_open",
                    "durationMs": 320,
                    "pairedSfxId": "sfx.whoosh_fast_hard"
                }
            ]
        }),
        &ctx,
    )
    .expect("atomic VFX + circle_open transition batch");
    assert!(batch_out.mutated);
    assert_eq!(doc.project.clip_vfx_stacks.len(), 2);
    assert_eq!(doc.project.transitions.len(), 1);
    assert_eq!(doc.project.audio_clips.len(), 1);

    // Explicit LGPLv2.1 filter audit across all 7 `VfxEffectKind`s: NEVER emit GPL `geq=` or `eq=`!
    for st in &doc.project.clip_vfx_stacks {
        let compiled = st
            .compile_ffmpeg_filter_for_segment(0, ugli_core::time::FLICKS_PER_SECOND, 540, 960)
            .expect("compiled LGPL VFX filter");
        assert!(
            !compiled.contains("geq=") && !compiled.contains("eq="),
            "Compiled VFX filter MUST NEVER emit GPL `geq=` or `eq=`: {compiled}"
        );
    }

    // Stateless Undo & Redo across `clipVfxStacks`
    tools::execute_with_context(&mut doc, 2, "undo", &json!({}), &ctx).expect("undo batch");
    assert!(doc.project.clip_vfx_stacks.is_empty());
    tools::execute_with_context(&mut doc, 3, "redo", &json!({}), &ctx).expect("redo batch");
    assert_eq!(doc.project.clip_vfx_stacks.len(), 2);

    // Verify `paired-seam-*` whoosh SFX cleanup across `set_transition` overwrite & `delete_transition`
    tools::execute_with_context(
        &mut doc,
        4,
        "set_transition",
        &json!({
            "seamIndex": 0,
            "kind": "radial",
            "durationMs": 280
        }),
        &ctx,
    )
    .expect("overwrite transition without pairedSfxId");
    assert!(
        doc.project.audio_clips.is_empty(),
        "Overwriting seam transition without pairedSfxId must purge prior paired-seam-* SFX clip"
    );
    tools::execute_with_context(
        &mut doc,
        5,
        "set_transition",
        &json!({
            "seamIndex": 0,
            "kind": "circle_open",
            "durationMs": 320,
            "pairedSfxId": "sfx.whoosh_fast_hard"
        }),
        &ctx,
    )
    .expect("re-attach pairedSfxId");
    assert_eq!(doc.project.audio_clips.len(), 1);

    // Also add a `behindSubject: true` TimedText + `behindSubject: true` ClipAnimation to verify end-to-end depth compositing!
    tools::execute_with_context(
        &mut doc,
        6,
        "apply_text_template",
        &json!({
            "templateId": "viral_hook_bold",
            "sourceId": sid_a,
            "text": "BEHIND SPEAKER",
            "startMs": 100,
            "endMs": 900,
            "behindSubject": true
        }),
        &ctx,
    )
    .expect("apply_text_template behindSubject TimedText");
    tools::execute_with_context(
        &mut doc,
        7,
        "apply_animation_template",
        &json!({
            "template": "hook_title_card",
            "sourceId": sid_a,
            "startMs": 100,
            "endMs": 800,
            "title": "DEPTH HOOK",
            "behindSubject": true
        }),
        &ctx,
    )
    .expect("apply behindSubject ClipAnimation");

    let out_mp4 = tmp.path().join("vfx_all_7_rendered.mp4");
    let exp = run_movie_export(
        &doc,
        8,
        &tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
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
    .expect("render all 7 LGPL ClipVfxStack effects + circle_open xfade in bundled FFmpeg");
    assert!(matches!(exp, ExportRunOutcome::Completed { .. }));
    let probed_out = tools.probe_asset(&out_mp4).expect("probe rendered VFX MP4");
    assert_eq!(
        (probed_out.width, probed_out.height),
        (Some(540), Some(960))
    );

    // Delete transition and verify `paired-seam-0` SFX clip is purged cleanly too
    tools::execute_with_context(
        &mut doc,
        8,
        "delete_transition",
        &json!({ "seamIndex": 0 }),
        &ctx,
    )
    .expect("delete transition");
    assert!(doc.project.transitions.is_empty());
    assert!(
        doc.project.audio_clips.is_empty(),
        "delete_transition must purge paired-seam-0 SFX clip"
    );
}

#[test]
fn cross_os_onnx_speaker_matting_and_behind_subject_compositing_preserve_foreground_speaker() {
    let tmp = TempDir::new();
    let w = 180u32;
    let h = 320u32;

    // 1. Build synthetic dark-background portrait frame with bright skin-tone speaker in center
    let mut bg_rgb = vec![18u8; (w as usize) * (h as usize) * 3];
    for y in 70..315 {
        for x in 48..132 {
            let idx = ((y as usize) * (w as usize) + (x as usize)) * 3;
            bg_rgb[idx] = 225;
            bg_rgb[idx + 1] = 182;
            bg_rgb[idx + 2] = 156;
        }
    }

    // 2. Test `YuNet`-guided portrait silhouette matte & `composite_behind_subject_rgb24`
    let face = FaceBBox {
        x: 0.34,
        y: 0.22,
        width: 0.32,
        height: 0.20,
    };
    let matte = build_portrait_silhouette_matte(&bg_rgb, w, h, Some(face));
    assert!(matte.foreground_coverage_ratio > 0.20 && matte.foreground_coverage_ratio < 0.75);

    // Full-width bright Pulp `#FF5500` horizontal banner across `y = 85..135` (passes behind speaker head!)
    let mut banner_rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 85..135 {
        for x in 10..(w - 10) {
            let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
            banner_rgba[i] = 255;
            banner_rgba[i + 1] = 85;
            banner_rgba[i + 2] = 0;
            banner_rgba[i + 3] = 255;
        }
    }
    let composited = composite_behind_subject_rgb24(&bg_rgb, &banner_rgba, &matte.alpha_mask, w, h);

    // Left background margin (`x=20, y=105`) MUST show the bright Pulp `#FF5500` banner!
    let left_i = (105usize * (w as usize) + 20usize) * 3;
    assert_eq!(composited[left_i], 255);
    assert_eq!(composited[left_i + 1], 85);

    // Center speaker head (`x=90, y=105`) MUST retain speaker skin pixels `(225, 182, 156)` ON TOP of banner!
    let head_i = (105usize * (w as usize) + 90usize) * 3;
    assert_eq!(composited[head_i], 225);
    assert_eq!(composited[head_i + 1], 182);
    assert_eq!(composited[head_i + 2], 156);

    // 3. Exercise real `ort` ONNX Runtime `MattingBackend::OnnxSegmentation` when `onnxruntime` dylib is present
    if locate_onnxruntime_dylib(&[]).is_some() {
        let model_path = tmp.path().join("minimal_matting.onnx");
        fs::write(&model_path, encode_minimal_portrait_matting_onnx()).unwrap();
        let onnx_matte = segment_person_alpha_rgb24(&bg_rgb, w, h, Some(&model_path), None, &[])
            .expect("ort ONNX person segmentation");
        assert_eq!(onnx_matte.backend, MattingBackend::OnnxSegmentation);
        assert_eq!(onnx_matte.alpha_mask.len(), (w * h) as usize);
    }

    // 4. Verify projectless MCP `manage_clip_vfx(list_presets)` & zero new `fc_*` prefixes
    let vfx_mcp = call_tool(&json!({
        "name": "manage_clip_vfx",
        "arguments": { "action": "list_presets" }
    }))
    .expect("projectless manage_clip_vfx over MCP");
    assert!(
        vfx_mcp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("vfx.chromatic_aberration")
    );

    let all_tools = mcp_tools();
    let names: Vec<&str> = all_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"manage_clip_vfx"));
    assert!(names.contains(&"auto_grade_clips"));
    assert!(names.contains(&"render_lottie_overlay"));
    let allowed_legacy_fc = [
        "fc_captions_get",
        "fc_captions_edit",
        "fc_captions_translate",
        "fc_transcript_correct",
        "fc_glossary_get",
        "fc_glossary_add",
        "fc_cuts_suggest",
    ];
    for n in names {
        if n.starts_with("fc_") {
            assert!(
                allowed_legacy_fc.contains(&n),
                "Forbidden new fc_* tool: {n}"
            );
        }
    }
}
