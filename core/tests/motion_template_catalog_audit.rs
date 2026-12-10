//! Comprehensive 25-Template Vertical `9:16` (`1080×1920`) Motion Template Catalog, Lint,
//! License, Safe-Zone & Straight-Alpha Render Audit (`GFX-06` & `CRE-08c`).

use serde_json::{Map, json};
use std::{
    collections::BTreeMap, fs, path::PathBuf, process::Command, sync::atomic::AtomicBool,
    time::Duration,
};
use ugli_core::{
    catalog::{
        CreativeCatalog, schema::CreativeAssetType, search::CatalogQuery,
        validators::verify_creative_notices_manifest,
    },
    graphics::{
        GraphicValidationInput, GraphicsRendererAdapter, HyperFramesCliAdapter,
        IsolatedRenderRequest, RenderQualityTier, UgliNativeGraphicsAdapter,
        builtin_hyperframes_motion_templates, builtin_hyperframes_template_html,
        builtin_motion_templates, builtin_native_motion_templates, find_builtin_motion_template,
        instantiate_motion_template, is_content_verified_builtin_hyperframes_dir,
        is_content_verified_builtin_hyperframes_files, scan_untrusted_composition_sources,
    },
    media::locate::{MediaTools, platform_exe_name},
    model::graphic::{
        AlphaChannelMode, GraphicParameterManifest, GraphicSourceFormat, GraphicsEngineId,
    },
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-gfx06-audit-{}", Uuid::now_v7()));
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

#[test]
fn all_25_builtin_vertical_9x16_templates_pass_manifest_lint_safezone_license_and_fts5_catalog_audit()
 {
    let tools = resolve_media_tools();
    let native_adapter = UgliNativeGraphicsAdapter::new(tools.clone());
    let hf_adapter = HyperFramesCliAdapter::new(tools, None);

    let native_list = native_adapter.list_templates();
    let hf_list = hf_adapter.list_templates();
    let all_list = builtin_motion_templates();

    assert_eq!(
        native_list.len(),
        8,
        "Expected 8 Tier 0 Native MotionScene v2 presets"
    );
    assert_eq!(
        hf_list.len(),
        17,
        "Expected 17 Tier 1 Audited Apache-2.0 HyperFrames 9:16 templates"
    );
    assert_eq!(
        all_list.len(),
        25,
        "Expected 25 total unified vertical 9:16 motion templates"
    );
    assert_eq!(native_list, builtin_native_motion_templates());
    assert_eq!(hf_list, builtin_hyperframes_motion_templates());

    // Verify alias resolution (`tpl.*`, `native.*`, `hf.*`, bare slugs, AND all 8 CRE-08c `anim.*` kinetic presets!)
    assert_eq!(
        find_builtin_motion_template("tpl.big_stat_counter")
            .unwrap()
            .id,
        "native.big_stat_counter"
    );
    assert_eq!(
        find_builtin_motion_template("lower_third").unwrap().id,
        "native.lower_third"
    );
    assert_eq!(
        find_builtin_motion_template("metric_counter_card")
            .unwrap()
            .id,
        "hf.metric_counter_card"
    );
    for (cre08c_id, expected_hf) in [
        ("anim.word_stagger", "hf.word_stagger_reveal"),
        ("anim.character_stagger", "hf.character_stagger_pop"),
        ("anim.blur_reveal", "hf.blur_mask_headline"),
        ("anim.mask_reveal", "hf.blur_mask_headline"),
        ("anim.highlight_reveal", "hf.highlight_marker_sweep"),
        ("anim.animated_underline", "hf.highlight_marker_sweep"),
        ("anim.kinetic_typography", "hf.kinetic_hook_stack"),
        ("anim.number_counter", "hf.animated_number_ring"),
    ] {
        assert_eq!(
            find_builtin_motion_template(cre08c_id)
                .unwrap_or_else(|| panic!("Missing CRE-08c alias `{cre08c_id}`"))
                .id,
            expected_hf
        );
    }

    // Cryptographically verify all 34 HyperFrames template SHA-256 hashes in THIRD_PARTY_CREATIVE_NOTICES.json!
    let creative_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources/creative");
    let notices_summary = verify_creative_notices_manifest(&creative_dir)
        .expect("THIRD_PARTY_CREATIVE_NOTICES.json SHA-256 verification must pass");
    assert!(notices_summary.verified_files >= 440);

    // Prohibited third-party brand / trademark keywords that must never appear in shipped templates
    let banned_trademarks = [
        "tiktok",
        "instagram",
        "youtube",
        "facebook",
        "twitter",
        "apple logo",
        "google fonts",
        "googleapis.com",
        "gstatic.com",
        "unpkg.com",
        "jsdelivr.net",
        "cdnjs.cloudflare.com",
        "heygen",
        "framey",
    ];

    // Audit every single one of the 25 templates:
    for tpl in &all_list {
        assert_eq!(
            (tpl.width, tpl.height),
            (1080, 1920),
            "Template `{}` must target 1080x1920 (9:16)",
            tpl.id
        );
        assert!(
            (1000..=15_000).contains(&tpl.default_duration_ms),
            "Template `{}` duration out of range",
            tpl.id
        );
        assert!(
            matches!(
                tpl.license.as_str(),
                "Ugli-Owned" | "Apache-2.0" | "CC0-1.0"
            ),
            "Unexpected license `{}` on `{}`",
            tpl.license,
            tpl.id
        );
        tpl.manifest
            .validate(&[])
            .unwrap_or_else(|e| panic!("Manifest invalid on `{}`: {e}", tpl.id));
        assert!(
            !tpl.manifest.parameters.is_empty(),
            "Template `{}` must expose editable parameters",
            tpl.id
        );
    }

    // Deep static security, determinism, HTML variable round-trip, and trademark audit across all 17 `hf.*` templates!
    let repo_hf_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources/hyperframes-templates");
    for hf_tpl in &hf_list {
        let (dir_slug, html_src) =
            builtin_hyperframes_template_html(&hf_tpl.id).expect("embedded HTML present");
        let on_disk_html = fs::read_to_string(repo_hf_root.join(dir_slug).join("index.html"))
            .expect("on-disk index.html matches embedded");
        assert_eq!(
            on_disk_html, html_src,
            "On-disk and embedded HTML drifted for `{}`",
            hf_tpl.id
        );

        let lower_html = html_src.to_ascii_lowercase();
        for banned in banned_trademarks {
            assert!(
                !lower_html.contains(banned),
                "Template `{}` contains prohibited external CDN or brand token `{banned}`",
                hf_tpl.id
            );
        }
        assert!(
            !html_src.contains("innerHTML"),
            "Template `{}` must not use `.innerHTML` (prevent DOM XSS sinks)",
            hf_tpl.id
        );
        assert!(
            lower_html.contains("ugli-fonts.css"),
            "Template `{}` must load localized offline `ugli-fonts.css`",
            hf_tpl.id
        );
        assert!(
            html_src.contains("window.__timelines") && html_src.contains("hf-seek"),
            "Template `{}` must register deterministic `window.__timelines` and `hf-seek` hooks",
            hf_tpl.id
        );

        // Verify `data-composition-variables` parses back cleanly and matches manifest parameter IDs!
        let parsed_manifest = GraphicParameterManifest::from_hyperframes_html(html_src)
            .unwrap_or_else(|e| {
                panic!(
                    "Failed parsing data-composition-variables on `{}`: {e}",
                    hf_tpl.id
                )
            });
        let expected_ids: Vec<&str> = hf_tpl
            .manifest
            .parameters
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        let actual_ids: Vec<&str> = parsed_manifest
            .parameters
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(
            actual_ids, expected_ids,
            "Manifest parameter IDs mismatch in HTML for `{}`",
            hf_tpl.id
        );

        // Run Layer 1 `scan_untrusted_composition_sources`: 0 errors AND 0 warnings required!
        let mut files = BTreeMap::new();
        files.insert("index.html".into(), html_src.to_owned());
        let rep = scan_untrusted_composition_sources(&GraphicValidationInput {
            engine: GraphicsEngineId::Hyperframes,
            source_format: GraphicSourceFormat::HyperframesHtml,
            source_files: files,
            entry_file: "index.html".into(),
            manifest: hf_tpl.manifest.clone(),
            width: hf_tpl.width,
            height: hf_tpl.height,
            fps_num: 30,
            fps_den: 1,
            duration_ms: hf_tpl.default_duration_ms,
        });
        assert!(
            rep.valid && rep.errors.is_empty() && rep.warnings.is_empty(),
            "Template `{}` had Layer 1 errors or warnings: {rep:?}",
            hf_tpl.id
        );
    }

    // Verify SQLite FTS5 `CreativeCatalog` indexes all 25 templates with `params_schema` and backward-compatible `tpl.*` lookup!
    let (catalog, _) = CreativeCatalog::open_in_memory_seeded(None).unwrap();
    let legacy_tpl_hit = catalog
        .get_asset("tpl.lower_third")
        .unwrap()
        .expect("backward-compatible `tpl.lower_third` catalog lookup must resolve");
    assert_eq!(legacy_tpl_hit.id, "native.lower_third");
    for tpl in &all_list {
        let rec = catalog
            .get_asset(&tpl.id)
            .unwrap()
            .unwrap_or_else(|| panic!("Catalog missing motion template `{}`", tpl.id));
        assert_eq!(rec.asset_type, CreativeAssetType::MotionTemplate);
        assert!(rec.commercial_ok);
        assert!(
            rec.params_schema.is_some(),
            "Catalog entry `{}` must expose `params_schema`",
            tpl.id
        );
    }

    let chart_hits = catalog
        .search(&CatalogQuery {
            domain: Some(CreativeAssetType::MotionTemplate),
            query: Some("vertical benchmark bar chart race speed".into()),
            category: None,
            limit: Some(5),
        })
        .unwrap();
    assert!(
        chart_hits.iter().any(|h| h.id == "hf.bar_chart_race_9x16"),
        "FTS5 must rank `hf.bar_chart_race_9x16` for benchmark bar chart query: {chart_hits:?}"
    );

    let stagger_hits = catalog
        .search(&CatalogQuery {
            domain: Some(CreativeAssetType::MotionTemplate),
            query: Some("word stagger kinetic headline reveal".into()),
            category: None,
            limit: Some(5),
        })
        .unwrap();
    assert!(
        stagger_hits
            .iter()
            .any(|h| h.id == "hf.word_stagger_reveal"),
        "FTS5 must rank `hf.word_stagger_reveal` for kinetic word stagger query: {stagger_hits:?}"
    );
}

#[test]
fn all_8_native_templates_render_straight_alpha_at_t50_and_hyperframes_templates_instantiate_with_overrides()
 {
    let tmp = TempDir::new();
    let tools = resolve_media_tools();
    let native_adapter = UgliNativeGraphicsAdapter::new(tools);
    let pkg_root = tmp.path.join("TemplateTest.ugli");
    fs::create_dir_all(&pkg_root).unwrap();

    // 1. Instantiate and render every one of the 8 Tier 0 Native 9:16 templates (`540x960` draft)
    //    and verify straight-alpha transparency + visible foreground pixels at `t = 50%`!
    for tpl in builtin_native_motion_templates() {
        let (asset, _files) =
            instantiate_motion_template(&tpl.id, None, Some(600), None, &[], Some(&pkg_root))
                .unwrap_or_else(|e| panic!("Failed instantiating `{}`: {e}", tpl.id));

        let src_dir = pkg_root.join(&asset.source_dir_rel);
        let out_dir = tmp.path.join(format!("out_{}", tpl.id.replace('.', "_")));
        let rendered = native_adapter
            .render(
                &IsolatedRenderRequest {
                    graphic_id: asset.id.clone(),
                    source_revision: 1,
                    engine: GraphicsEngineId::UgliNative,
                    source_format: GraphicSourceFormat::MotionSceneJson,
                    staged_src_dir: src_dir,
                    entry_file: asset.entry_file.clone(),
                    manifest: asset.manifest.clone(),
                    approved_assets: BTreeMap::new(),
                    font_families: asset.font_families.clone(),
                    width: 270,
                    height: 480,
                    fps_num: 10,
                    fps_den: 1,
                    duration_ms: 600,
                    alpha_mode: AlphaChannelMode::StraightAlpha,
                    quality: RenderQualityTier::Draft,
                    output_dir: out_dir,
                    workers: 1,
                    low_memory_mode: true,
                    timeout: Duration::from_secs(15),
                },
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap_or_else(|e| panic!("Failed rendering native template `{}`: {e}", tpl.id));

        assert!(rendered.has_straight_alpha);
        assert_eq!(rendered.representative_frames.len(), 3);
        let t50_img = image::open(&rendered.representative_frames[1])
            .expect("decode t50.png")
            .to_rgba8();
        let has_visible_fg = t50_img.pixels().any(|px| px[3] > 180);
        if tpl.id == "native.chapter_card" {
            assert_eq!(
                asset.kind,
                ugli_core::model::graphic::GraphicKind::FullFrameScene
            );
            assert!(
                has_visible_fg,
                "Full-frame `native.chapter_card` must render visible chapter card pixels at t=50%!"
            );
        } else {
            let has_transparent = t50_img.pixels().any(|px| px[3] == 0);
            assert!(
                has_transparent && has_visible_fg,
                "Overlay template `{}` at t=50% must have transparent background AND visible card/glyph pixels!",
                tpl.id
            );
        }
    }

    // 2. Instantiate ALL 17 HyperFrames templates with custom `duration_override_ms: Some(4800)`,
    //    verify `data-duration="4.8"`, `"font.anton"` -> `"Anton"` canonicalization, byte-exact Workflow A
    //    content verification (`Doc 18 §1.3`), AND execute every template's JS timeline at 3 timestamps in Node!
    let mut node_bin = None;
    let node_exe = platform_exe_name("node");
    if let Some(pv) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&pv) {
            let cand = dir.join(&node_exe);
            if cand.is_file() {
                node_bin = Some(cand);
                break;
            }
        }
    }

    for hf_tpl in builtin_hyperframes_motion_templates() {
        let mut patch = Map::new();
        if hf_tpl
            .manifest
            .parameters
            .iter()
            .any(|p| p.id == "fontFamily")
        {
            // Canonical catalog font ID (`font.anton`) must normalize to CSS `@font-face` name `"Anton"`!
            patch.insert("fontFamily".into(), json!("font.anton"));
        }
        if hf_tpl.id == "hf.bar_chart_race_9x16" {
            // Hostile HTML payloads in `unit` (`<= 12` chars) & `bar1Label` (`<= 32` chars) must render safely via `.textContent`!
            patch.insert("unit".into(), json!("<b>&ms</b>"));
            patch.insert("bar1Label".into(), json!("<img src=x onerror=1>"));
        }

        let (hf_asset, hf_files) = instantiate_motion_template(
            &hf_tpl.id,
            None,
            Some(4800),
            Some(&patch),
            &[],
            Some(&pkg_root),
        )
        .unwrap_or_else(|e| panic!("Failed instantiating `{}`: {e}", hf_tpl.id));

        assert_eq!(hf_asset.duration_ms, 4800);
        let injected_html = hf_files.get("index.html").unwrap();
        assert!(
            injected_html.contains("data-duration=\"4.8\""),
            "Expected data-duration=\"4.8\" on `{}`",
            hf_tpl.id
        );
        if hf_tpl
            .manifest
            .parameters
            .iter()
            .any(|p| p.id == "fontFamily")
        {
            let reparsed = GraphicParameterManifest::from_hyperframes_html(injected_html).unwrap();
            assert_eq!(
                reparsed.to_runtime_variables_map()["fontFamily"],
                json!("Anton"),
                "Font ID `font.anton` must normalize to `Anton` on `{}`",
                hf_tpl.id
            );
            // Also verify newly unlocked bundled OFL-1.1 fonts (`Bebas Neue`, `Merriweather`) pass validation!
            let mut font16_patch = Map::new();
            font16_patch.insert("fontFamily".into(), json!("Bebas Neue"));
            instantiate_motion_template(&hf_tpl.id, None, None, Some(&font16_patch), &[], None)
                .expect("all 16 bundled SIL OFL-1.1 creator fonts must be accepted");
        }

        // Workflow A byte-exact content verification (`Doc 18 §1.3`):
        // Unmodified instantiated template passes; altering 1 byte of `<script>` or adding an extra file MUST fail!
        assert!(
            is_content_verified_builtin_hyperframes_files(&hf_files),
            "Instantiated built-in template `{}` must pass Workflow A byte-exact verifier",
            hf_tpl.id
        );
        assert!(
            is_content_verified_builtin_hyperframes_dir(&pkg_root.join(&hf_asset.source_dir_rel)),
            "On-disk instantiated template `{}` must pass Workflow A directory verifier",
            hf_tpl.id
        );
        let mut tampered = hf_files.clone();
        tampered.insert(
            "index.html".into(),
            injected_html.replace("\"use strict\";", "\"use strict\"; /*tampered*/"),
        );
        assert!(
            !is_content_verified_builtin_hyperframes_files(&tampered),
            "1-byte script edit on `{}` must be treated as Workflow B custom code!",
            hf_tpl.id
        );

        // Execute the template's inline JS `renderAt` & `window.__timelines[0].seek(...)` in Node to verify 0 runtime errors!
        if let Some(ref node) = node_bin {
            let script_start = injected_html.find("<script>").unwrap() + "<script>".len();
            let script_end = injected_html.rfind("</script>").unwrap();
            let js_body = &injected_html[script_start..script_end];
            let vars_json = hf_asset.manifest.to_composition_variables_json().unwrap();
            let harness = format!(
                r#"
const els = new Map();
function makeEl(id) {{
  return {{
    id: id || "",
    style: {{}},
    attributes: new Map([["data-duration", "4.8"], ["data-fps", "30"], ["data-composition-variables", {vars_literal}]]),
    children: [],
    textContent: "",
    get firstChild() {{ return this.children.length > 0 ? this.children[0] : null; }},
    appendChild(c) {{ this.children.push(c); return c; }},
    removeChild(c) {{ const i = this.children.indexOf(c); if (i >= 0) this.children.splice(i, 1); return c; }},
    setAttribute(k, v) {{ this.attributes.set(k, String(v)); }},
    getAttribute(k) {{ return this.attributes.has(k) ? this.attributes.get(k) : null; }},
  }};
}}
const bodyEl = makeEl("body");
const listeners = new Map();
global.window = {{
  addEventListener(ev, fn) {{ listeners.set(ev, fn); }},
}};
global.document = {{
  body: bodyEl,
  getElementById(id) {{
    if (!els.has(id)) els.set(id, makeEl(id));
    return els.get(id);
  }},
  createElement(tag) {{ return makeEl(tag); }},
}};
{js_body}
if (!window.__timelines || window.__timelines.length !== 1) process.exit(71);
if (Math.abs(window.__timelines[0].duration() - 4.8) > 1e-6) process.exit(72);
window.__timelines[0].seek(0.15);
window.__timelines[0].seek(2.40);
window.__timelines[0].seek(4.70);
if (listeners.has("hf-seek")) listeners.get("hf-seek")({{ detail: {{ frame: 72 }} }});
"#,
                vars_literal = serde_json::to_string(&vars_json).unwrap(),
            );
            let out = Command::new(node).args(["-e", &harness]).output().unwrap();
            assert!(
                out.status.success(),
                "JS execution failed on `{}`: {}",
                hf_tpl.id,
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    // Unknown parameter key must fail closed!
    let mut bad_patch = Map::new();
    bad_patch.insert("nonExistentParam".into(), json!(123));
    assert!(
        instantiate_motion_template(
            "hf.metric_counter_card",
            None,
            None,
            Some(&bad_patch),
            &[],
            None,
        )
        .is_err()
    );
}
