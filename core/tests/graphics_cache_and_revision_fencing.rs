//! Integration & Empirical Verification Suite for `GFX-04` (`GraphicsRendererAdapter` &
//! Telemetry-Free `HyperFramesCliAdapter`) and `GFX-05` (10-Input `blake3` Render Cache,
//! `POC 6` Zero-Regen Deduplication, Stale-Revision Atomic Fencing, Failure Preservation,
//! Orphan-Job Crash Recovery & Draft-to-Final Export Promotion).

use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use ugli_core::{
    cutlist::CutList,
    export::runner::{MovieExportRequest, run_movie_export},
    graphics::{
        EngineStatus, GraphicRenderCache, GraphicValidationInput, GraphicsError,
        GraphicsJobLifecycle, GraphicsJobManager, GraphicsRendererAdapter, HyperFramesCliAdapter,
        IsolatedRenderRequest, MotionTemplateSummary, RenderProgressTick, RenderQualityTier,
        RenderedArtifact, UgliNativeGraphicsAdapter, ValidationReport,
        static_validate_hyperframes_composition, sweep_orphaned_graphic_jobs,
    },
    media::locate::{MediaTools, platform_exe_name},
    model::{
        graphic::{
            AlphaChannelMode, GraphicAsset, GraphicKind, GraphicParameterManifest,
            GraphicParameterSpec, GraphicParameterType, GraphicRenderState, GraphicSourceFormat,
            GraphicsEngineId,
        },
        overlay::{CutawayMode, GraphicAnchor, MediaOverlay, OverlayFrameStyle, OverlayKind},
        project::{Project, ProjectCanvas},
    },
    project::Document,
    time::FLICKS_PER_SECOND,
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-gfx0405-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolve_media_tools() -> MediaTools {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .expect("FFmpeg and ffprobe on PATH")
}

fn locate_node_bin() -> Option<PathBuf> {
    let node_name = platform_exe_name("node");
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(&node_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Instrumented wrapper around `UgliNativeGraphicsAdapter` counting real render invocations
/// and supporting simulated slow / failing revisions for `POC 6` & stale-revision race testing.
struct CountingSvgAdapter {
    inner: UgliNativeGraphicsAdapter,
    spawn_count: Arc<AtomicUsize>,
    delay_ms_by_rev: BTreeMap<u64, u64>,
    fail_revs: Vec<u64>,
}

impl GraphicsRendererAdapter for CountingSvgAdapter {
    fn engine_id(&self) -> GraphicsEngineId {
        GraphicsEngineId::UgliNative
    }

    fn engine_version(&self) -> String {
        "0.1.0-test".into()
    }

    fn detect_availability(&self) -> EngineStatus {
        self.inner.detect_availability()
    }

    fn list_templates(&self) -> Vec<MotionTemplateSummary> {
        vec![]
    }

    fn validate(&self, spec: &GraphicValidationInput) -> Result<ValidationReport, GraphicsError> {
        self.inner.validate(spec)
    }

    fn render(
        &self,
        req: &IsolatedRenderRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(RenderProgressTick),
    ) -> Result<RenderedArtifact, GraphicsError> {
        self.spawn_count.fetch_add(1, Ordering::SeqCst);
        if let Some(&delay_ms) = self.delay_ms_by_rev.get(&req.source_revision) {
            let steps = (delay_ms / 15).max(1);
            for _ in 0..steps {
                if cancel.load(Ordering::Relaxed) {
                    return Err(GraphicsError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        if self.fail_revs.contains(&req.source_revision) {
            return Err(GraphicsError::LintFailed {
                message: "Simulated lint/syntax error on revision".into(),
                diagnostics: vec![],
            });
        }
        self.inner.render(req, cancel, on_progress)
    }
}

#[test]
fn hyperframes_cli_adapter_enforces_env_clear_telemetry_off_strict_vars_alpha_check_qa_stills_and_timeout_kill()
 {
    let tmp = TempDir::new();
    let tools = resolve_media_tools();

    // 1. Static validator blocks external URLs (including protocol-relative `//`), `file://`,
    //    `Date.now()`, `setInterval()`, `setTimeout()`, and `child_process`
    let mut bad_files = BTreeMap::new();
    bad_files.insert(
        "index.html".into(),
        r#"<!DOCTYPE html>
<html>
<body data-width="1080" data-height="1920">
  <script src="//cdn.attacker.tld/gsap.js"></script>
  <script>
    setTimeout(() => {}, 50);
    fetch("file:///etc/passwd");
  </script>
</body>
</html>"#
            .into(),
    );
    let bad_rep = static_validate_hyperframes_composition(&GraphicValidationInput {
        engine: GraphicsEngineId::Hyperframes,
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_files: bad_files,
        entry_file: "index.html".into(),
        manifest: GraphicParameterManifest::default(),
        width: 1080,
        height: 1920,
        fps_num: 30,
        fps_den: 1,
        duration_ms: 1000,
    });
    assert!(!bad_rep.valid);
    let err_codes: Vec<&str> = bad_rep.errors.iter().map(|d| d.code.as_str()).collect();
    assert!(err_codes.contains(&"external_network_url"));
    assert!(err_codes.contains(&"unsafe_file_url"));
    assert!(err_codes.contains(&"non_deterministic_clock"));

    // 2. Missing runtime pack returns structured `MissingRuntimePack` hint
    let missing_adapter =
        HyperFramesCliAdapter::new(tools.clone(), Some(tmp.path.join("nonexistent_pack")));
    assert!(matches!(
        missing_adapter.detect_availability(),
        EngineStatus::MissingRuntimePack { .. }
    ));

    // 3. Stage a self-contained portable runtime directory using real local `node` + bundled `ffmpeg`
    let Some(system_node) = locate_node_bin() else {
        return;
    };
    let rt_dir = tmp.path.join("GraphicsRuntime/v1");
    fs::create_dir_all(rt_dir.join("bin")).unwrap();
    fs::create_dir_all(rt_dir.join("node_modules/@hyperframes/cli/dist")).unwrap();
    fs::copy(
        &system_node,
        rt_dir.join("bin").join(platform_exe_name("node")),
    )
    .unwrap();

    fs::write(
        rt_dir.join("node_modules/@hyperframes/cli/package.json"),
        r#"{"name":"@hyperframes/cli","version":"0.10.18"}"#,
    )
    .unwrap();

    // Deterministic CLI harness script verifying `env_clear()`, `HYPERFRAMES_NO_TELEMETRY=1`,
    // `DO_NOT_TRACK=1`, `--strict-variables`, `--refuse-outside-files`, and rendering real straight-alpha video via `HYPERFRAMES_FFMPEG_PATH`!
    let mock_cli_js = r#"
const fs = require("fs");
const { spawnSync } = require("child_process");

const args = process.argv.slice(2);
const subcmd = args[0];

// Verify zero host environment leakage (`CARGO_MANIFEST_DIR` is always set on parent Cargo test runner!) & mandatory telemetry-disable flags!
if (process.env.CARGO_MANIFEST_DIR || process.env.CARGO || process.env.ANTHROPIC_API_KEY) {
  console.error("SECRET_LEAKED_INTO_SUBPROCESS");
  process.exit(91);
}
if (process.env.HYPERFRAMES_NO_TELEMETRY !== "1" || process.env.DO_NOT_TRACK !== "1") {
  console.error("TELEMETRY_NOT_DISABLED");
  process.exit(92);
}

if (subcmd === "check") {
  const stagedRoot = args[1];
  const fontsDir = stagedRoot + "/fonts";
  if (!fs.existsSync(stagedRoot + "/ugli-fonts.css") || !fs.existsSync(fontsDir) || fs.readdirSync(fontsDir).length === 0) {
    console.error("OFFLINE_FONTS_NOT_STAGED_IN_CHECK");
    process.exit(94);
  }
  console.log(JSON.stringify({ valid: true, errors: [], warnings: [] }));
  process.exit(0);
}

if (subcmd === "render") {
  const stagedRoot = args[1];
  const fontsDir = stagedRoot + "/fonts";
  if (!fs.existsSync(stagedRoot + "/ugli-fonts.css") || !fs.existsSync(fontsDir) || fs.readdirSync(fontsDir).length === 0) {
    console.error("OFFLINE_FONTS_NOT_STAGED_IN_RENDER");
    process.exit(95);
  }
  if (!args.includes("--strict-variables") || !args.includes("--refuse-outside-files")) {
    console.error("MISSING_SECURITY_FLAGS");
    process.exit(93);
  }
  const getOpt = (flag) => {
    const idx = args.indexOf(flag);
    return idx >= 0 ? args[idx + 1] : null;
  };
  const outPath = getOpt("--output");
  const fmt = getOpt("--format");
  const htmlSrc = fs.existsSync(stagedRoot + "/index.html") ? fs.readFileSync(stagedRoot + "/index.html", "utf8") : "";
  const wMatch = htmlSrc.match(/data-width=["'](\d+)["']/i);
  const hMatch = htmlSrc.match(/data-height=["'](\d+)["']/i);
  const w = Number(getOpt("--width") || (wMatch && wMatch[1]) || 540);
  const h = Number(getOpt("--height") || (hMatch && hMatch[1]) || 960);
  const dur = Number(getOpt("--end") || getOpt("--duration") || 1.0);
  const varsFile = getOpt("--variables-file");
  const vars = JSON.parse(fs.readFileSync(varsFile, "utf8"));

  if (vars.mode === "hang_forever") {
    setInterval(() => {}, 1000);
    return;
  }

  console.log(JSON.stringify({ progress: 0.45 }));
  const ffmpeg = process.env.HYPERFRAMES_FFMPEG_PATH;
  // If `vars.mode === "drop_alpha"`, emit a 100% opaque black frame to prove `verify_rendered_graphic_output` catches `AlphaDropped`!
  const lavfi = vars.mode === "drop_alpha"
    ? `color=c=black@1.0:s=${w}x${h}:r=30:d=${dur},format=rgba`
    : `color=c=black@0.0:s=${w}x${h}:r=30:d=${dur},format=rgba,drawbox=x=${Math.floor(w*0.2)}:y=${Math.floor(h*0.3)}:w=${Math.floor(w*0.6)}:h=${Math.floor(h*0.25)}:color=0xFF5500@1.0:t=fill`;

  const ffArgs = fmt === "webm"
    ? ["-y", "-v", "error", "-f", "lavfi", "-i", lavfi, "-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p", "-auto-alt-ref", "0", "-metadata:s:v:0", "alpha_mode=1", outPath]
    : ["-y", "-v", "error", "-f", "lavfi", "-i", lavfi, "-c:v", "prores_ks", "-profile:v", "4444", "-pix_fmt", "yuva444p10le", outPath];

  const res = spawnSync(ffmpeg, ffArgs, { stdio: "inherit" });
  console.log(JSON.stringify({ progress: 0.92 }));
  if (res.error) console.error(res.error.message);
  process.exit(res.status ?? 1);
}
"#;
    fs::write(
        rt_dir.join("node_modules/@hyperframes/cli/dist/index.js"),
        mock_cli_js,
    )
    .unwrap();

    // Note: Cargo always sets `CARGO_MANIFEST_DIR` and `CARGO` in the parent test runner environment,
    // so `mock_cli_js` asserting both are undefined proves `Command::env_clear()` stripped the host env!

    let adapter = HyperFramesCliAdapter::new(tools.clone(), Some(rt_dir));
    let src_dir = tmp.path.join("comp_src");
    fs::create_dir_all(&src_dir).unwrap();
    let clean_html = r#"<!DOCTYPE html>
<html>
<body data-width="540" data-height="960">
  <div id="card">+300%</div>
  <script>window.__timelines = [{ duration: () => 1.0, seek: () => {}, pause: () => {} }];</script>
</body>
</html>"#;
    fs::write(src_dir.join("index.html"), clean_html).unwrap();

    let make_manifest = |mode_val: &str| GraphicParameterManifest {
        schema_version: 1,
        parameters: vec![GraphicParameterSpec {
            id: "mode".into(),
            label: "Mode".into(),
            param_type: GraphicParameterType::String,
            value: json!(mode_val),
            default: None,
            group: None,
            max_length: Some(32),
            min: None,
            max: None,
            step: None,
            unit: None,
            allowed_fonts: vec![],
            options: vec![],
            accept_kinds: vec![],
            optional: false,
        }],
    };

    let mut val_files = BTreeMap::new();
    val_files.insert("index.html".into(), clean_html.into());
    let input = GraphicValidationInput {
        engine: GraphicsEngineId::Hyperframes,
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_files: val_files,
        entry_file: "index.html".into(),
        manifest: make_manifest("normal"),
        width: 540,
        height: 960,
        fps_num: 30,
        fps_den: 1,
        duration_ms: 1000,
    };
    assert_eq!(adapter.resolve_runtime().unwrap().version, "0.10.18");
    if let ugli_core::graphics::SandboxCapability::DegradedTemplateOnly { .. } =
        ugli_core::graphics::cached_sandbox_capability().capability
    {
        assert!(matches!(
            adapter.validate(&input),
            Err(GraphicsError::SandboxViolation(_))
        ));
        return;
    }
    let status = adapter.detect_availability();
    assert!(
        matches!(&status, EngineStatus::Installed { version, .. } if version == "0.10.18"),
        "{status:?}"
    );

    let check_rep = adapter.validate(&input).expect("hyperframes check --json");
    assert!(
        check_rep.valid,
        "clean composition must pass check: {check_rep:?}"
    );

    // Render valid transparent composition at custom non-standard `420x180` lower-third dimensions ->
    // verify straight-alpha output, exact `420x180` 3 QA stills (`t10.png`, `t50.png`, `t85.png`),
    // AND zero in-place mutation of `src_dir` (`ugli-fonts.css` must not pollute `src_dir`)!
    let mut progress_ticks = Vec::new();
    let artifact = adapter
        .render(
            &IsolatedRenderRequest {
                graphic_id: "gfx_hf_1".into(),
                source_revision: 1,
                engine: GraphicsEngineId::Hyperframes,
                source_format: GraphicSourceFormat::HyperframesHtml,
                staged_src_dir: src_dir.clone(),
                entry_file: "index.html".into(),
                manifest: make_manifest("normal"),
                approved_assets: BTreeMap::new(),
                font_families: vec![],
                width: 420,
                height: 180,
                fps_num: 30,
                fps_den: 1,
                duration_ms: 1000,
                alpha_mode: AlphaChannelMode::StraightAlpha,
                quality: RenderQualityTier::Final,
                output_dir: tmp.path.join("out_ok"),
                workers: 2,
                low_memory_mode: false,
                timeout: Duration::from_secs(20),
            },
            &AtomicBool::new(false),
            &mut |tick| progress_ticks.push(tick.progress_pct),
        )
        .expect("render valid transparent HyperFrames composition");
    assert!(
        !src_dir.join("ugli-fonts.css").exists() && !src_dir.join("fonts").exists(),
        "HyperFramesCliAdapter::render must never mutate caller `src_dir` in-place!"
    );
    assert!(artifact.has_straight_alpha);
    assert!(artifact.output_path.is_file());
    assert_eq!(
        artifact.representative_frames.len(),
        3,
        "Expected 10%, 50%, 85% QA stills"
    );
    for still_path in &artifact.representative_frames {
        let decoded = image::open(still_path).expect("decode custom-aspect QA still PNG");
        assert_eq!(
            (decoded.width(), decoded.height()),
            (420, 180),
            "Custom-aspect QA still must preserve exact (420, 180) dimensions, not collapse to N x 1!"
        );
    }
    assert!(progress_ticks.contains(&100));

    // Verify `AlphaDropped` fails closed when 100% opaque black output is produced
    let dropped_res = adapter.render(
        &IsolatedRenderRequest {
            graphic_id: "gfx_hf_drop".into(),
            source_revision: 1,
            engine: GraphicsEngineId::Hyperframes,
            source_format: GraphicSourceFormat::HyperframesHtml,
            staged_src_dir: src_dir.clone(),
            entry_file: "index.html".into(),
            manifest: make_manifest("drop_alpha"),
            approved_assets: BTreeMap::new(),
            font_families: vec![],
            width: 540,
            height: 960,
            fps_num: 30,
            fps_den: 1,
            duration_ms: 600,
            alpha_mode: AlphaChannelMode::StraightAlpha,
            quality: RenderQualityTier::Final,
            output_dir: tmp.path.join("out_drop"),
            workers: 1,
            low_memory_mode: true,
            timeout: Duration::from_secs(20),
        },
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(
        matches!(dropped_res, Err(GraphicsError::AlphaDropped(_))),
        "Expected AlphaDropped on 100% opaque frame, got {dropped_res:?}"
    );

    // Verify watchdog timeout kills hung render cleanly within ~400 ms!
    let hung_res = adapter.render(
        &IsolatedRenderRequest {
            graphic_id: "gfx_hf_hang".into(),
            source_revision: 1,
            engine: GraphicsEngineId::Hyperframes,
            source_format: GraphicSourceFormat::HyperframesHtml,
            staged_src_dir: src_dir,
            entry_file: "index.html".into(),
            manifest: make_manifest("hang_forever"),
            approved_assets: BTreeMap::new(),
            font_families: vec![],
            width: 540,
            height: 960,
            fps_num: 30,
            fps_den: 1,
            duration_ms: 600,
            alpha_mode: AlphaChannelMode::StraightAlpha,
            quality: RenderQualityTier::Draft,
            output_dir: tmp.path.join("out_hang"),
            workers: 1,
            low_memory_mode: true,
            timeout: Duration::from_millis(350),
        },
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(hung_res, Err(GraphicsError::RenderTimeout(_))));
}

#[test]
fn poc6_blake3_cache_deduplication_stale_revision_fencing_failure_preservation_orphan_sweep_and_export_promotion()
 {
    let tmp = TempDir::new();
    let tools = resolve_media_tools();
    let pkg_root = tmp.path.join("MyReel.ugli");
    fs::create_dir_all(&pkg_root).unwrap();

    // Synthesize a base 1.2s clip inside `MyReel.ugli/media/` so we also verify package-relative
    // `rec.rel_path` resolution and end-to-end export pre-flight promotion
    fs::create_dir_all(pkg_root.join("media")).unwrap();
    let base_clip = pkg_root.join("media").join("base.mp4");
    let enc = ugli_core::export::runner::probe_best_h264_encoder(&tools.ffmpeg);
    let st = std::process::Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x12141A:s=540x960:r=30:d=1.2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:sample_rate=48000:duration=1.2",
            "-c:v",
            &enc.codec,
        ])
        .args(enc.extra_args.iter().map(String::as_str))
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(&base_clip)
        .status()
        .unwrap();
    assert!(st.success());

    let mut proj = Project::with_canvas(
        "GFX-05 Cache & Fencing".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = tools.probe(&base_clip, 0).unwrap().source;
    let sid_str = src.id.as_uuid().to_string();
    proj.add_source(src).unwrap();
    let mut doc = Document::empty(proj);
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    let spawn_count = Arc::new(AtomicUsize::new(0));
    let mut delays = BTreeMap::new();
    delays.insert(10, 350); // Rev 10 is slow (350ms) so Rev 11 can overtake/cancel it!
    let adapter = Arc::new(CountingSvgAdapter {
        inner: UgliNativeGraphicsAdapter::new(tools.clone()),
        spawn_count: Arc::clone(&spawn_count),
        delay_ms_by_rev: delays,
        fail_revs: vec![12], // Rev 12 simulates a render failure to verify failure preservation!
    });

    let mut mgr = GraphicsJobManager::new(&tmp.path.join("cache"), tools.ffmpeg.clone(), Some(8));
    mgr.register_adapter(adapter);
    assert_eq!(mgr.max_concurrent_jobs(), 2);

    let make_manifest = |amt: i64| GraphicParameterManifest {
        schema_version: 1,
        parameters: vec![GraphicParameterSpec {
            id: "amount".into(),
            label: "Amount".into(),
            param_type: GraphicParameterType::Number,
            value: json!(amt),
            default: Some(json!(300)),
            group: None,
            max_length: None,
            min: Some(0.0),
            max: Some(10_000.0),
            step: Some(1.0),
            unit: None,
            allowed_fonts: vec![],
            options: vec![],
            accept_kinds: vec![],
            optional: false,
        }],
    };

    let gfx = GraphicAsset {
        id: "gfx_badge".into(),
        name: "Badge".into(),
        kind: GraphicKind::OverlayTransparent,
        engine: GraphicsEngineId::UgliNative,
        engine_version: "0.1.0-test".into(),
        source_format: GraphicSourceFormat::Svg,
        source_dir_rel: "graphics/gfx_badge/src".into(),
        entry_file: "badge.svg".into(),
        template_id: None,
        manifest: make_manifest(300),
        approved_asset_refs: vec![],
        font_families: vec!["Space Grotesk".into()],
        width: 512,
        height: 512,
        fps_num: 15,
        fps_den: 1,
        duration_ms: 400,
        frame_count: 6,
        alpha_mode: AlphaChannelMode::StraightAlpha,
        source_revision: 1,
        render_status: GraphicRenderState::Unrendered,
        draft_artifact: None,
        final_artifact: None,
        preview_frames_rel: vec![],
        diagnostics: vec![],
    };
    let mut svg_files = BTreeMap::new();
    svg_files.insert(
        "badge.svg".into(),
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><circle cx="256" cy="256" r="140" fill="#FF5500"/></svg>"##
            .into(),
    );
    let src_dir = gfx.write_source_files(&pkg_root, &svg_files).unwrap();
    doc.project.graphic_assets.push(gfx);

    // Place 3 timeline copies referencing the same `gfx_badge` (`POC 6`)
    for idx in 0..3 {
        doc.project.media_overlays.push(MediaOverlay {
            id: format!("ovl-copy-{idx}"),
            source_id: sid_str.clone(),
            asset_path: String::new(),
            instance_id: None,
            kind: OverlayKind::FloatingCard,
            start_flicks: 0,
            end_flicks: (FLICKS_PER_SECOND * 4) / 10,
            track_index: 1,
            source_offset_flicks: 0,
            x: 0.1 * (idx as f64),
            y: 0.2,
            width: 0.3,
            height: 0.3,
            corner_radius: 0.0,
            shadow_opacity: 0.0,
            opacity: 1.0,
            fade_ms: 0,
            mute_overlay_audio: true,
            cutaway_mode: CutawayMode::Overlay,
            frame_style: OverlayFrameStyle::None,
            ken_burns: None,
            behind_subject: false,
            graphic_asset_id: Some("gfx_badge".into()),
            anchor: GraphicAnchor::EditedTime {
                start_ms: Some(idx * 200),
            },
            scale: 1.0,
            rotation_deg: 0.0,
            source_in_ms: 0,
            source_out_ms: None,
            z_index: idx as i32,
        });
    }
    doc.validate().unwrap();

    // 1. Initial create (`amount = 300`, `rev 1`): `spawn_count == 1`, `cache_hit == false`
    let j1 = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s1 = mgr.wait_for_job(&j1, Duration::from_secs(8)).unwrap();
    assert_eq!(s1.state, GraphicsJobLifecycle::Completed);
    assert!(!s1.cache_hit);
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    mgr.commit_job_to_document(&mut doc, &j1, Some(&pkg_root))
        .unwrap();
    assert_eq!(
        doc.project.graphic_assets[0].render_status,
        GraphicRenderState::DraftReady
    );

    // 2. Move / scale / rotate Copy #2 + rewrite file (new mtime, identical bytes) -> `0` renders (`cache_hit == true`)!
    doc.project.media_overlays[1].x = 0.35;
    doc.project.media_overlays[1].scale = 0.85;
    doc.project.media_overlays[1].rotation_deg = -6.0;
    fs::write(
        src_dir.join("badge.svg"),
        svg_files.get("badge.svg").unwrap(),
    )
    .unwrap();
    let j_dup = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s_dup = mgr.job_status(&j_dup).unwrap();
    assert!(s_dup.cache_hit);
    assert_eq!(s_dup.render_duration_ms, 0);
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    // 3. Mutate parameter `amount: 300 -> 500` (`rev 2`): `1` new render (`spawn_count == 2`)
    doc.project.graphic_assets[0].manifest = make_manifest(500);
    doc.project.graphic_assets[0].source_revision = 2;
    let j2 = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s2 = mgr.wait_for_job(&j2, Duration::from_secs(8)).unwrap();
    assert_eq!(s2.state, GraphicsJobLifecycle::Completed);
    assert!(!s2.cache_hit);
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // 4. Undo parameter back to `amount: 300` (`rev 3` with `amount = 300`): `0` renders (`cache_hit == true`!)
    doc.project.graphic_assets[0].manifest = make_manifest(300);
    doc.project.graphic_assets[0].source_revision = 3;
    let j_undo = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s_undo = mgr.job_status(&j_undo).unwrap();
    assert!(
        s_undo.cache_hit,
        "POC 6: undoing parameter back to 300 must hit blake3 cache in 0 ms!"
    );
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);
    mgr.commit_job_to_document(&mut doc, &j_undo, Some(&pkg_root))
        .unwrap();

    // 5. Stale-Revision Race Condition Test:
    //    Enqueue slow `rev 10` (`amount = 700`), then immediately advance to `rev 11` (`amount = 800`):
    //    `rev 10` is cancelled AND attempting to commit `rev 10` is blocked by `StaleRevisionDiscarded`!
    doc.project.graphic_assets[0].manifest = make_manifest(700);
    doc.project.graphic_assets[0].source_revision = 10;
    let j_slow_10 = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();

    doc.project.graphic_assets[0].manifest = make_manifest(800);
    doc.project.graphic_assets[0].source_revision = 11;
    let j_fast_11 = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s11 = mgr
        .wait_for_job(&j_fast_11, Duration::from_secs(8))
        .unwrap();
    assert_eq!(s11.state, GraphicsJobLifecycle::Completed);
    mgr.commit_job_to_document(&mut doc, &j_fast_11, Some(&pkg_root))
        .unwrap();

    let _ = mgr.wait_for_job(&j_slow_10, Duration::from_secs(2));
    let stale_commit = mgr.commit_job_to_document(&mut doc, &j_slow_10, Some(&pkg_root));
    assert!(
        matches!(
            stale_commit,
            Err(GraphicsError::StaleRevisionDiscarded {
                job_revision: 10,
                current_revision: 11
            })
        ),
        "Stale revision 10 must NEVER overwrite revision 11!"
    );

    // 5b. Undo + Re-Edit ABA Race Test (`rev 10 [amount=700] -> undo -> re-edit rev 10 [amount=777]`):
    //     Even though `source_revision` is `10` on both, `target_revision_digest` MUST reject `j_slow_10`!
    doc.project.graphic_assets[0].source_revision = 10;
    doc.project.graphic_assets[0].manifest = make_manifest(777);
    let aba_commit = mgr.commit_job_to_document(&mut doc, &j_slow_10, Some(&pkg_root));
    assert!(
        matches!(
            aba_commit,
            Err(GraphicsError::StaleRevisionDiscarded {
                job_revision: 10,
                current_revision: 10
            })
        ),
        "Undo + Re-Edit ABA race at identical source_revision=10 must be fenced by target_revision_digest!"
    );
    doc.project.graphic_assets[0].source_revision = 11;
    doc.project.graphic_assets[0].manifest = make_manifest(800);

    // 6. Failure Preservation Test (`rev 12` fails -> `rev 11` draft_artifact remains active!)
    doc.project.graphic_assets[0].manifest = make_manifest(999);
    doc.project.graphic_assets[0].source_revision = 12;
    let j_fail_12 = mgr
        .enqueue_render(
            &doc.project.graphic_assets[0],
            src_dir.clone(),
            BTreeMap::new(),
            Some(pkg_root.clone()),
            RenderQualityTier::Draft,
        )
        .unwrap();
    let s12 = mgr
        .wait_for_job(&j_fail_12, Duration::from_secs(5))
        .unwrap();
    assert_eq!(s12.state, GraphicsJobLifecycle::Failed);
    mgr.commit_job_to_document(&mut doc, &j_fail_12, Some(&pkg_root))
        .unwrap();
    assert_eq!(
        doc.project.graphic_assets[0].render_status,
        GraphicRenderState::Failed {
            keep_previous_revision: Some(11)
        }
    );
    assert_eq!(
        doc.project.graphic_assets[0]
            .draft_artifact
            .as_ref()
            .unwrap()
            .source_revision,
        11
    );

    // 7. Orphan-Job Crash Recovery (`job.json` with unlocked `worker.lock` -> swept & restored!)
    doc.project.graphic_assets[0].source_revision = 11;
    doc.project.graphic_assets[0].manifest = make_manifest(800);
    doc.project.graphic_assets[0].render_status = GraphicRenderState::Rendering {
        job_id: "gjob_crashed".into(),
        progress_pct: 42,
    };
    let gdir = doc.project.graphic_assets[0]
        .package_graphic_dir(&pkg_root)
        .unwrap();
    fs::write(gdir.join("job.json"), r#"{"jobId":"gjob_crashed"}"#).unwrap();
    let swept = sweep_orphaned_graphic_jobs(&mut doc, &pkg_root, Some(&tmp.path.join("cache")));
    assert_eq!(swept, 1);
    assert!(!gdir.join("job.json").exists());
    assert_eq!(
        doc.project.graphic_assets[0].render_status,
        GraphicRenderState::DraftReady
    );

    // 8. Export Pre-Flight Draft -> Final Promotion (`promote_draft_graphics_for_final_export` + `run_movie_export`)
    let promoted = mgr
        .promote_draft_graphics_for_final_export(&mut doc, &pkg_root)
        .expect("promote draft graphic to final ProRes 4444");
    assert_eq!(promoted, 1);
    assert_eq!(
        doc.project.graphic_assets[0].render_status,
        GraphicRenderState::FinalReady
    );
    assert!(doc.project.graphic_assets[0].final_artifact.is_some());

    // Clear `ovl.asset_path` so `run_movie_export` proves package-relative `rec.rel_path` resolution via `.ugli` ancestor!
    for ovl in &mut doc.project.media_overlays {
        ovl.asset_path.clear();
    }

    let out_mp4 = tmp.path.join("final_with_promoted_gfx.mp4");
    run_movie_export(
        &doc,
        1,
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
    .expect("export MP4 compositing promoted GraphicAsset");
    assert!(out_mp4.is_file());

    // 9. Bounded LRU Cache Eviction with Active-Session Pin Set (`GraphicRenderCache::evict_lru`)
    let lru_cache = GraphicRenderCache::with_max_bytes(&tmp.path.join("lru_cache"), u64::MAX);
    let sample_art = s11.artifact.expect("completed render artifact");
    let key_old_pinned = "aa00000000000000000000000000000000000000000000000000000000000001";
    let key_old_unpinned = "bb00000000000000000000000000000000000000000000000000000000000002";
    let key_newest = "cc00000000000000000000000000000000000000000000000000000000000003";
    lru_cache.store(key_old_pinned, &sample_art).unwrap();
    let one_entry_bytes = lru_cache.total_bytes();
    assert!(one_entry_bytes > 0);
    lru_cache.store(key_old_unpinned, &sample_art).unwrap();
    lru_cache.store(key_newest, &sample_art).unwrap();
    assert!(lru_cache.total_bytes() >= one_entry_bytes * 3);

    // Pin the oldest entry (`key_old_pinned`) and cap budget to 2 entries -> `key_old_unpinned` MUST be evicted while `key_old_pinned` and `key_newest` survive!
    let mut pins = BTreeSet::new();
    pins.insert(key_old_pinned.to_owned());
    let evicted = lru_cache
        .evict_lru(one_entry_bytes * 2 + 128, &pins)
        .expect("evict LRU entries exceeding budget");
    assert_eq!(evicted, 1);
    assert!(
        lru_cache.lookup(key_old_pinned).is_some(),
        "Pinned oldest entry must never be evicted!"
    );
    assert!(
        lru_cache.lookup(key_old_unpinned).is_none(),
        "Oldest unpinned entry must be evicted first!"
    );
    assert!(
        lru_cache.lookup(key_newest).is_some(),
        "Most recently accessed entry must survive!"
    );

    // 10. MotionSceneJson override escaping with quotes & newlines (`"He said \"Hi\"\nLine 2"`)
    let native_adapter = UgliNativeGraphicsAdapter::new(tools);
    let motion_dir = tmp.path.join("motion_quote_src");
    fs::create_dir_all(&motion_dir).unwrap();
    fs::write(
        motion_dir.join("scene.json"),
        r##"{"title":"Quote","layers":[{"name":"t1","kind":"text","text":"{{headline}}","color":"#FF5500","width":240.0,"height":90.0,"start":0.0,"end":0.4,"keys":[{"at":0.0,"x":160.0,"y":90.0,"scale":1.0,"rotation":0.0,"opacity":1.0}]}]}"##,
    )
    .unwrap();
    let quote_manifest = GraphicParameterManifest {
        schema_version: 1,
        parameters: vec![GraphicParameterSpec {
            id: "headline".into(),
            label: "Headline".into(),
            param_type: GraphicParameterType::String,
            value: json!("He said \"Hi\"\nLine 2"),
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
        }],
    };
    let quote_art = native_adapter
        .render(
            &IsolatedRenderRequest {
                graphic_id: "gfx_quote".into(),
                source_revision: 1,
                engine: GraphicsEngineId::UgliNative,
                source_format: GraphicSourceFormat::MotionSceneJson,
                staged_src_dir: motion_dir,
                entry_file: "scene.json".into(),
                manifest: quote_manifest,
                approved_assets: BTreeMap::new(),
                font_families: vec![],
                width: 320,
                height: 180,
                fps_num: 10,
                fps_den: 1,
                duration_ms: 400,
                alpha_mode: AlphaChannelMode::StraightAlpha,
                quality: RenderQualityTier::Draft,
                output_dir: tmp.path.join("out_quote"),
                workers: 1,
                low_memory_mode: true,
                timeout: Duration::from_secs(10),
            },
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("render MotionSceneJson with JSON-escaped quotes and newline");
    assert!(quote_art.output_path.is_file());
}
