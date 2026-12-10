//! Offline 16-family `SIL OFL-1.1` font bundle, script/emoji fallback, & 4-surface typography tests (`CRE-07`, `POC 6`).

use cosmic_text::SwashCache;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, path::PathBuf, process::Command};
use ugli_core::{
    captions::{
        appearance::{Appearance, Position},
        ass::{AssCaptionStyle, caption_ass_header, caption_ass_header_with_font},
    },
    catalog::{CreativeCatalog, schema::CreativeAssetType, search::CatalogQuery},
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    settings::paths::OsPaths,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
    typography::{
        TextRasterRequest, build_isolated_font_system, bundled_creator_font_families,
        bundled_font_families, escape_ffmpeg_filter_path, find_bundled_font,
        generate_hyperframes_fonts_css, libass_fonts_dir, rasterize_text_rgba,
        resolve_bundled_font_asset, shape_and_measure_text,
    },
};
use uuid::Uuid;

fn resolve_test_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

#[test]
fn all_16_ofl_creator_families_and_5_fallbacks_verify_sha256_and_licenses() {
    let all = bundled_font_families();
    assert_eq!(all.len(), 21, "expected 16 creator + 5 fallback families");
    let creators = bundled_creator_font_families();
    assert_eq!(creators.len(), 16);

    let expected_creator_ids = [
        "font.inter",
        "font.montserrat",
        "font.poppins",
        "font.anton",
        "font.bebas_neue",
        "font.barlow_condensed",
        "font.oswald",
        "font.archivo",
        "font.space_grotesk",
        "font.sora",
        "font.dm_sans",
        "font.manrope",
        "font.playfair_display",
        "font.fraunces",
        "font.merriweather",
        "font.jetbrains_mono",
    ];
    for id in expected_creator_ids {
        let fam = find_bundled_font(id).unwrap_or_else(|| panic!("missing creator font `{id}`"));
        assert_eq!(fam.role, "creator");
        assert_eq!(fam.license, "OFL-1.1");
    }

    let mut total_faces = 0usize;
    let mut total_bytes = 0u64;
    for fam in all {
        assert!(
            fam.license_file.is_file(),
            "missing license file for {}: {}",
            fam.id,
            fam.license_file.display()
        );
        let lic_bytes = fs::read(&fam.license_file).unwrap();
        let lic_sha = format!("{:x}", Sha256::digest(&lic_bytes));
        assert_eq!(
            lic_sha, fam.license_sha256,
            "license SHA-256 mismatch on {}",
            fam.id
        );

        for face in &fam.faces {
            assert!(
                face.file_path.is_file(),
                "missing TTF face {} for {}",
                face.file_path.display(),
                fam.id
            );
            let ttf_bytes = fs::read(&face.file_path).unwrap();
            assert_eq!(ttf_bytes.len() as u64, face.size_bytes);
            // Check TrueType (`00 01 00 00` or `true`) / OpenType (`OTTO`) sfnt signature.
            assert!(ttf_bytes.len() > 64);
            let sig = &ttf_bytes[0..4];
            assert!(
                sig == [0x00, 0x01, 0x00, 0x00] || sig == b"OTTO" || sig == b"true",
                "invalid sfnt magic on {}",
                face.file_name
            );
            let sha = format!("{:x}", Sha256::digest(&ttf_bytes));
            assert_eq!(
                sha, face.sha256,
                "TTF SHA-256 mismatch on {}",
                face.file_name
            );
            total_faces += 1;
            total_bytes += face.size_bytes;
        }
    }

    assert_eq!(total_faces, 45);
    assert!(
        total_bytes <= 18 * 1024 * 1024,
        "expected font bundle <= 18 MiB, got {total_bytes} bytes"
    );
}

#[test]
fn poc6_isolated_offline_shaping_and_rasterization_zero_notdef_across_scripts_and_emoji() {
    let mut font_system = build_isolated_font_system(None, &[]).expect("isolated FontSystem");
    let mut swash_cache = SwashCache::new();

    // 1. All 16 creator families shape & rasterize cleanly with 0 `.notdef` glyphs and non-empty straight-alpha pixels.
    for fam in bundled_creator_font_families() {
        let req = TextRasterRequest {
            text: "Ship 10x Faster $49/mo",
            font_id_or_family: &fam.id,
            font_size_px: 56.0,
            line_height_mult: 1.18,
            weight: 700,
            italic: false,
            color_rgba: [255, 85, 0, 255],
            max_width_px: Some(720.0),
            padding_px: 8,
            align: None,
        };
        let buf = rasterize_text_rgba(&mut font_system, &mut swash_cache, &req).unwrap();
        assert_eq!(
            buf.metrics.missing_glyph_count, 0,
            "unexpected .notdef glyph in {}",
            fam.id
        );
        assert!(buf.metrics.fallback_warning.is_none());
        let non_transparent = buf
            .straight_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count();
        assert!(
            non_transparent > 200,
            "expected visible rasterized glyph pixels for {}",
            fam.id
        );
    }

    // 2. Multilingual & RTL scripts (`Arabic`, `Hindi Devanagari`, `Malayalam`, `Cyrillic`) + Color Emoji (`Twemoji`).
    let multilingual_cases = [
        (
            "font.inter",
            "مرحبا بكم في استودियो الفيديو",
            true,
            "Arabic RTL",
        ),
        (
            "font.poppins",
            "नमस्ते क्रिएटर स्टूडियो भारत",
            false,
            "Hindi Devanagari",
        ),
        ("font.manrope", "മലയാളം വീഡിയോ എഡിറ്റർ", false, "Malayalam"),
        (
            "font.montserrat",
            "Привет мир видео монтажа",
            false,
            "Cyrillic",
        ),
        (
            "font.space_grotesk",
            "Launch Day 🚀🔥✨",
            false,
            "Color Emoji",
        ),
    ];

    for (font_id, sample_text, expect_rtl, label) in multilingual_cases {
        let req = TextRasterRequest {
            text: sample_text,
            font_id_or_family: font_id,
            font_size_px: 60.0,
            line_height_mult: 1.25,
            weight: 700,
            italic: false,
            color_rgba: [255, 255, 255, 255],
            max_width_px: Some(880.0),
            padding_px: 12,
            align: None,
        };
        let buf = rasterize_text_rgba(&mut font_system, &mut swash_cache, &req).unwrap();
        assert_eq!(
            buf.metrics.missing_glyph_count, 0,
            "POC 6 requires 0 .notdef glyphs on {label}, got {}",
            buf.metrics.missing_glyph_count
        );
        if expect_rtl {
            assert!(
                buf.metrics.has_rtl_run,
                "expected RTL bidi layout run on {label}"
            );
        }
        let png = buf.to_png_bytes().expect("valid PNG encode");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

        if label == "Color Emoji" {
            // Verify COLR emoji rasterized genuine non-grayscale color pixels (not white-only mask).
            let colored_pixels = buf
                .straight_rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|&&[r, g, b, a]| a > 64 && (r != g || g != b))
                .count();
            assert!(
                colored_pixels > 50,
                "expected multi-color Twemoji COLR pixels, got {colored_pixels}"
            );
        }
    }

    // 3. Deterministic reproducibility: rendering twice produces byte-identical straight-alpha RGBA & PNG.
    let det_req = TextRasterRequest {
        text: "Ugli Core 9:16 Studio 🚀",
        font_id_or_family: "font.anton",
        font_size_px: 72.0,
        line_height_mult: 1.15,
        weight: 400,
        italic: false,
        color_rgba: [251, 232, 194, 255],
        max_width_px: Some(840.0),
        padding_px: 10,
        align: None,
    };
    let r1 = rasterize_text_rgba(&mut font_system, &mut swash_cache, &det_req).unwrap();
    let r2 = rasterize_text_rgba(&mut font_system, &mut swash_cache, &det_req).unwrap();
    assert_eq!(r1.straight_rgba, r2.straight_rgba);

    // 4. Missing-glyph diagnostic guard (`glyph_id == 0` / uncovered CJK ideographs without CJK pack) triggers cleanly.
    let cjk_req = TextRasterRequest {
        text: "Test 漢字",
        font_id_or_family: "font.inter",
        font_size_px: 48.0,
        line_height_mult: 1.2,
        weight: 400,
        italic: false,
        color_rgba: [255, 255, 255, 255],
        max_width_px: None,
        padding_px: 4,
        align: None,
    };
    let cjk_metrics = shape_and_measure_text(&mut font_system, &cjk_req);
    assert!(
        cjk_metrics.missing_glyph_count >= 2,
        "expected >= 2 missing glyphs on unbundled CJK ideographs, got {:?}",
        cjk_metrics
    );
    assert!(cjk_metrics.fallback_warning.is_some());
}

#[test]
fn four_surface_css_libass_http_fts5_and_set_caption_style_unlocked() {
    // 1. HyperFrames & React 19 `@font-face` CSS generator (zero external Google Fonts URLs).
    let hf_css = generate_hyperframes_fonts_css("localfile://fonts");
    assert!(hf_css.contains("font-family: 'Montserrat'"));
    assert!(hf_css.contains("font-family: 'Anton'"));
    assert!(hf_css.contains("font-family: 'JetBrains Mono'"));
    assert!(hf_css.contains("url('localfile://fonts/Inter-Variable.ttf')"));
    assert!(!hf_css.contains("http://"));
    assert!(!hf_css.contains("https://"));
    assert!(!hf_css.contains("googleapis"));

    // 2. HTTP `/api/assets/fonts/:file` asset resolver blocks path traversal.
    let (inter_path, mime) = resolve_bundled_font_asset("Inter-Variable.ttf").unwrap();
    assert!(inter_path.is_file());
    assert_eq!(mime, "font/ttf");
    assert!(resolve_bundled_font_asset("../sfx/sfx_manifest.json").is_none());
    assert!(resolve_bundled_font_asset("LICENSES/inter-OFL.txt").is_none());
    assert!(resolve_bundled_font_asset("C:Inter-Variable.ttf").is_none());

    // 3. FFmpeg `libass` `fontsdir` escaping + live FFmpeg `libass` burn-in smoke test with bundled `Montserrat`.
    let escaped_win = escape_ffmpeg_filter_path(Path::new(r"C:\Program Files\Ugli\fonts"));
    assert_eq!(escaped_win, "C\\:/Program Files/Ugli/fonts");

    let fonts_dir = libass_fonts_dir().expect("bundled libass fonts_dir");
    let ass_hdr = caption_ass_header_with_font(
        AssCaptionStyle {
            language: "en".into(),
            bold: true,
            top: false,
            fraction: 0.055,
            color: "yellow".into(),
            background: "outline".into(),
            width: 540,
            height: 960,
        },
        String::new(),
        Some("font.montserrat"),
    );
    assert!(ass_hdr.text.contains("Style: Default,Montserrat Thin,"));
    // Legacy `caption_ass_header` without requested font keeps `FCCaptionLatinBold` for Studio parity.
    let legacy_hdr = caption_ass_header(
        AssCaptionStyle {
            language: "en".into(),
            bold: true,
            top: false,
            fraction: 0.055,
            color: "white".into(),
            background: "outline".into(),
            width: 540,
            height: 960,
        },
        String::new(),
    );
    assert!(legacy_hdr.text.contains("FCCaptionLatinBold"));
    // Arabic script auto-falls back to `Noto Sans Arabic` even when `font.anton` (Latin-only) is requested.
    let ar_hdr = caption_ass_header_with_font(
        AssCaptionStyle {
            language: "ar".into(),
            bold: true,
            top: false,
            fraction: 0.055,
            color: "white".into(),
            background: "outline".into(),
            width: 540,
            height: 960,
        },
        String::new(),
        Some("font.anton"),
    );
    assert!(ar_hdr.text.contains("Style: Default,Noto Sans Arabic,"));

    let tmp_dir = std::env::temp_dir().join(format!("ugli-cre07-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let ass_file = tmp_dir.join("sample.ass");
    let full_ass = format!(
        "{}Dialogue: 0,0:00:00.00,0:00:01.00,Default,,36,36,80,,SHIP FASTER\n",
        ass_hdr.text
    );
    fs::write(&ass_file, full_ass).unwrap();
    let vf = format!(
        "ass=filename='{}':fontsdir='{}'",
        escape_ffmpeg_filter_path(&ass_file),
        escape_ffmpeg_filter_path(&fonts_dir)
    );
    let ffmpeg = resolve_test_ffmpeg();
    let out = Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=270x480:d=0.2",
            "-vf",
            &vf,
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "FFmpeg libass burn-in with bundled fontsdir failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Verify burned-in yellow `Montserrat` glyph pixels are non-black AND test all 16 creator families in live `libass`!
    assert!(out.stdout.iter().any(|&b| b > 64));
    for fam in bundled_creator_font_families() {
        let fam_hdr = caption_ass_header_with_font(
            AssCaptionStyle {
                language: "en".into(),
                bold: true,
                top: false,
                fraction: 0.06,
                color: "yellow".into(),
                background: "outline".into(),
                width: 540,
                height: 960,
            },
            String::new(),
            Some(&fam.id),
        );
        let fam_ass_path = tmp_dir.join(format!("{}.ass", fam.slug));
        fs::write(
            &fam_ass_path,
            format!(
                "{}Dialogue: 0,0:00:00.00,0:00:01.00,Default,,36,36,80,,UGLI LITE\n",
                fam_hdr.text
            ),
        )
        .unwrap();
        let fam_vf = format!(
            "ass=filename='{}':fontsdir='{}'",
            escape_ffmpeg_filter_path(&fam_ass_path),
            escape_ffmpeg_filter_path(&fonts_dir)
        );
        let fam_out = Command::new(&ffmpeg)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=270x480:d=0.2",
                "-vf",
                &fam_vf,
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert!(fam_out.status.success());
        assert!(
            fam_out.stdout.iter().any(|&b| b > 64),
            "libass rendered 0 non-black pixels for creator font {}",
            fam.id
        );
    }

    // 4. SQLite FTS5 `CreativeCatalog` indexes all 21 font families and ranks typography intent queries.
    let paths = OsPaths::resolve().unwrap();
    let (catalog, summary) =
        CreativeCatalog::open_in_memory_seeded(Some(&paths.creative_resources_dir)).unwrap();
    assert_eq!(summary.font_count, 21);
    catalog.verify_fts_integrity().unwrap();
    for query in [
        "bold condensed hook depth",
        "monospace developer code",
        "editorial luxury serif",
    ] {
        let hits = catalog
            .search(&CatalogQuery {
                domain: Some(CreativeAssetType::Font),
                query: Some(query.into()),
                category: None,
                limit: Some(5),
            })
            .unwrap();
        assert!(!hits.is_empty(), "font query `{query}` returned 0 hits");
    }

    // 5. `Appearance::valid()` and `set_caption_style(fontId)` accept all 16 bundled OFL fonts and roll back unknown fonts.
    let valid_app = Appearance {
        preset: "bold".into(),
        font: "Montserrat".into(),
        weight: 800,
        size: 72,
        color: "#FFFFFF".into(),
        background: "outline".into(),
        position: Position { x: 0.5, y: 0.78 },
        highlight: true,
        highlight_color: "#FF5500".into(),
        avoid_bubble: true,
    };
    assert!(valid_app.valid());
    let mut invalid_app = valid_app.clone();
    invalid_app.font = "Comic Sans MS Unbundled".into();
    assert!(!invalid_app.valid());

    let mut proj = Project::with_canvas(
        "CRE-07 Caption Font Test".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let dur = Time(8 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: SourceId::new(),
        order: 0,
        path: tmp_dir.join("clip.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 2048,
            modified_at: chrono::Utc::now(),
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
    let mut doc = Document::empty(proj);
    let ctx = ToolContext::default();

    execute_with_context(
        &mut doc,
        0,
        "set_caption_style",
        &json!({
            "style": {
                "preset": "bold",
                "fontId": "font.montserrat",
                "activeWordHighlight": true,
                "highlightColor": "#FF5500"
            }
        }),
        &ctx,
    )
    .expect("set_caption_style with font.montserrat");
    assert_eq!(
        doc.captions.style.font_id.as_deref(),
        Some("font.montserrat")
    );
    assert_eq!(
        doc.captions.visuals.style.as_ref().map(|a| a.font.as_str()),
        Some("Montserrat")
    );

    // Passing human family name `"Space Grotesk"` normalizes `font_id` to canonical `"font.space_grotesk"`.
    execute_with_context(
        &mut doc,
        1,
        "set_caption_style",
        &json!({
            "style": {
                "preset": "bold",
                "fontId": "Space Grotesk",
                "activeWordHighlight": true,
                "highlightColor": "#FF5500"
            }
        }),
        &ctx,
    )
    .expect("set_caption_style with Space Grotesk family name");
    assert_eq!(
        doc.captions.style.font_id.as_deref(),
        Some("font.space_grotesk")
    );
    assert_eq!(
        doc.captions.visuals.style.as_ref().map(|a| a.font.as_str()),
        Some("Space Grotesk")
    );

    let before = doc.clone();
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "set_caption_style",
            &json!({
                "style": {
                    "fontId": "font.nonexistent_unbundled"
                }
            }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.captions, before.captions);

    // 6. `UgliVisual` `caption_glyphs` + `caption_ass_runs` preserves legacy `FCCaption*` for Inter/JetBrains Mono
    //    while emitting real `libass` GDI font faces for all 14 newly unlocked `OFL-1.1` creator families + script fallbacks.
    use ugli_core::captions::ass::{
        AssCaptionPlacement, AssCaptionRun, caption_ass_runs, caption_glyphs, caption_visual_event,
        caption_visual_header, caption_visual_header_with_font,
    };

    let legacy_inter = caption_glyphs(
        "Ship now",
        vec!["Ship".into(), "now".into()],
        true,
        "en",
        "Inter",
        vec![],
    );
    let legacy_inter_ass = caption_ass_runs(
        legacy_inter
            .runs
            .iter()
            .map(|r| AssCaptionRun {
                family: r.face.clone(),
                bold: true,
                size: 62.0,
                ink: "#FFFFFF".into(),
                underline: r.underline,
                text: r.text.clone(),
            })
            .collect(),
    );
    assert!(legacy_inter_ass.contains("\\fnFCCaptionLatinBold"));
    assert!(
        caption_visual_header(540, 960, "outline")
            .contains("Style: UgliVisual,FCCaptionLatinSemibold,")
    );

    let legacy_mono = caption_glyphs(
        "42ms",
        vec!["42ms".into()],
        true,
        "en",
        "JetBrains Mono",
        vec![],
    );
    let legacy_mono_ass = caption_ass_runs(
        legacy_mono
            .runs
            .iter()
            .map(|r| AssCaptionRun {
                family: r.face.clone(),
                bold: false,
                size: 62.0,
                ink: "#FFFFFF".into(),
                underline: false,
                text: r.text.clone(),
            })
            .collect(),
    );
    assert!(legacy_mono_ass.contains("\\fnFCCaptionMonoSemibold"));

    // Poppins covers Devanagari natively; Montserrat falls back to bundled `Noto Sans Arabic` on RTL Arabic.
    let poppins_hi = caption_glyphs("नमस्ते", vec!["नमस्ते".into()], true, "hi", "Poppins", vec![]);
    assert_eq!(poppins_hi.runs[0].face, "font.poppins");
    let montserrat_ar = caption_glyphs(
        "مرحبا",
        vec!["مرحبا".into()],
        true,
        "ar",
        "Montserrat",
        vec![],
    );
    assert_eq!(montserrat_ar.runs[0].face, "font.noto_sans_arabic");

    // Live FFmpeg `libass` burn-in of `UgliVisual` `caption_glyphs` + `caption_ass_runs` for `Montserrat` and `Anton`.
    for (font_name, expected_fn) in [
        ("Montserrat", "\\fnMontserrat Thin\\b1"),
        ("Anton", "\\fnAnton\\b1"),
    ] {
        let glyphs = caption_glyphs(
            "VIRAL HOOK",
            vec!["VIRAL".into(), "HOOK".into()],
            true,
            "en",
            font_name,
            vec![],
        );
        let body = caption_ass_runs(
            glyphs
                .runs
                .iter()
                .map(|r| AssCaptionRun {
                    family: r.face.clone(),
                    bold: true,
                    size: 64.0,
                    ink: "#FF5500".into(),
                    underline: r.underline,
                    text: r.text.clone(),
                })
                .collect(),
        );
        assert!(
            body.contains(expected_fn),
            "Expected {expected_fn} in UgliVisual ASS runs for {font_name}, got: {body}"
        );
        let vis_hdr = caption_visual_header_with_font(540, 960, "outline", Some(font_name), "en");
        let vis_evt = caption_visual_event(
            0,
            100,
            AssCaptionPlacement {
                left: 36,
                right: 36,
                x: 270.0,
                y: 480.0,
            },
            "en",
            &body,
        );
        let vis_ass_path = tmp_dir.join(format!("uglivisual_{font_name}.ass"));
        fs::write(&vis_ass_path, format!("{vis_hdr}{vis_evt}")).unwrap();
        let vis_vf = format!(
            "ass=filename='{}':fontsdir='{}'",
            escape_ffmpeg_filter_path(&vis_ass_path),
            escape_ffmpeg_filter_path(&fonts_dir)
        );
        let vis_out = Command::new(&ffmpeg)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=540x960:d=0.2",
                "-vf",
                &vis_vf,
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            vis_out.status.success(),
            "UgliVisual libass failed for {font_name}: {}",
            String::from_utf8_lossy(&vis_out.stderr)
        );
        let max_b = vis_out.stdout.iter().copied().max().unwrap_or(0);
        assert!(
            max_b > 220,
            "UgliVisual {font_name} failed to render visible pixels (max_byte={max_b})"
        );
    }

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn custom_font_security_validation_and_zero_memmap_file_lock() {
    use ugli_core::typography::{
        MAX_CUSTOM_FONT_BYTES, MAX_TTC_COLLECTION_FACES, validate_custom_font_bytes,
        validate_custom_font_file,
    };

    let tmp_dir = std::env::temp_dir().join(format!("ugli-cre07-sec-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Missing file and directory path are rejected.
    assert!(build_isolated_font_system(None, &[tmp_dir.join("missing.ttf")]).is_err());
    assert!(build_isolated_font_system(None, std::slice::from_ref(&tmp_dir)).is_err());

    // 2. Tiny (<64 B) and corrupt non-sfnt payloads are rejected.
    let tiny_path = tmp_dir.join("tiny.ttf");
    fs::write(&tiny_path, b"not a font").unwrap();
    assert!(validate_custom_font_file(&tiny_path).is_err());
    assert!(build_isolated_font_system(None, &[tiny_path]).is_err());

    let garbage_path = tmp_dir.join("garbage.ttf");
    fs::write(&garbage_path, vec![0xDEu8; 256]).unwrap();
    assert!(validate_custom_font_file(&garbage_path).is_err());
    assert!(build_isolated_font_system(None, &[garbage_path]).is_err());

    // 3. Truncated / out-of-bounds sfnt table offset is rejected before parser runs.
    let mut corrupt_sfnt = vec![0u8; 128];
    corrupt_sfnt[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    corrupt_sfnt[4..6].copy_from_slice(&4u16.to_be_bytes()); // 4 tables
    for (idx, tag) in [b"head", b"hhea", b"maxp", b"cmap"].into_iter().enumerate() {
        let rec = 12 + idx * 16;
        corrupt_sfnt[rec..rec + 4].copy_from_slice(tag);
        corrupt_sfnt[rec + 8..rec + 12].copy_from_slice(&90u32.to_be_bytes());
        corrupt_sfnt[rec + 12..rec + 16].copy_from_slice(&500u32.to_be_bytes()); // 90+500 > 128!
    }
    assert!(validate_custom_font_bytes(&corrupt_sfnt).is_err());

    // 4. `.ttc` collection bomb (`num_fonts > 16`) is rejected.
    let mut ttc_bomb = vec![0u8; 256];
    ttc_bomb[0..4].copy_from_slice(b"ttcf");
    ttc_bomb[4..6].copy_from_slice(&1u16.to_be_bytes());
    ttc_bomb[6..8].copy_from_slice(&0u16.to_be_bytes());
    ttc_bomb[8..12].copy_from_slice(&(MAX_TTC_COLLECTION_FACES + 1).to_be_bytes());
    assert!(validate_custom_font_bytes(&ttc_bomb).is_err());

    // 5. Oversized (> 25 MiB) custom font file is rejected via metadata length check.
    let oversized_path = tmp_dir.join("oversized.ttf");
    {
        let f = fs::File::create(&oversized_path).unwrap();
        f.set_len(MAX_CUSTOM_FONT_BYTES + 128).unwrap();
    }
    assert!(validate_custom_font_file(&oversized_path).is_err());
    assert!(build_isolated_font_system(None, &[oversized_path]).is_err());

    // 6. Valid custom `.ttf` loads via owned `load_font_data` (no `memmap2` file lock: immediate deletion succeeds!).
    let anton = find_bundled_font("font.anton").expect("bundled Anton");
    let custom_copy = tmp_dir.join("BrandAnton.ttf");
    fs::copy(&anton.faces[0].file_path, &custom_copy).unwrap();
    let mut fs_with_custom = build_isolated_font_system(None, std::slice::from_ref(&custom_copy))
        .expect("valid custom TTF accepted");
    fs::remove_file(&custom_copy)
        .expect("custom TTF file must not remain memory-mapped/locked by FontSystem");
    let shaped = shape_and_measure_text(
        &mut fs_with_custom,
        &TextRasterRequest {
            text: "BRAND HOOK",
            font_id_or_family: "Anton",
            weight: 400,
            italic: false,
            font_size_px: 64.0,
            line_height_mult: 1.15,
            max_width_px: None,
            align: None,
            color_rgba: [255, 255, 255, 255],
            padding_px: 12,
        },
    );
    assert_eq!(shaped.missing_glyph_count, 0);
    assert!(shaped.glyph_count >= 9);

    let _ = fs::remove_dir_all(&tmp_dir);
}
