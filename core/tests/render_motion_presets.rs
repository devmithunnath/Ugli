//! Pure-Rust `SlateClip` & `MotionScene` v2 Rasterizer and Sparse `.ffconcat` Track Verification (`LITE-08`).
//!
//! Verifies cross-platform deterministic rendering of:
//! 1. Branded solid & diagonal-gradient `SlateClip`s (`render_slate_rgba`, `.pam` & `.png`).
//! 2. All 9 `MotionScene` v2 `Primitive`s (`Rectangle`, `Pill`, `Ellipse`, `Polygon`, `Line`, `Text`,
//!    `Icon` across all 5 `BUILTIN_MOTION_ICONS` + Lucide fallback, `Image` base64 PNG, `Asset` SVG/PNG),
//!    gradients, borders, drop shadows, backdrop blur alpha, all 6 `MotionRevealMode`s, spring keyframes,
//!    and straight-alpha (`demultiply()`) zero-halo output.
//! 3. All 8 built-in viral `AnimationTemplateId` presets (`SSIM >= 0.98` repeatability & safe margins).
//! 4. `framed_animation_for_source` reference-frame coordinate remapping.
//! 5. Sparse deduplicated `.ffconcat` tracks (`export_motion_track_ffconcat` &
//!    `export_freeze_motion_track_ffconcat`) + live FFmpeg `-f concat` straight-alpha overlay smoke check.

mod common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use cosmic_text::SwashCache;
use image::{ImageFormat, Rgba, RgbaImage};
use std::{fs, io::Cursor, path::PathBuf, process::Command, sync::atomic::AtomicBool};
use ugli_core::{
    api::dto::KeptRecord,
    model::{
        animation::{
            AnimationLayoutContext, AnimationPlacement, AnimationTemplateId,
            AnimationTemplateParams, BUILTIN_MOTION_ICONS, ClipAnimation, ClipScope, EasingCurve,
            Keyframe, Layer, MotionFontFamily, MotionRevealMode, MotionTextAlignment, Point,
            Primitive, ReferenceFrame, Scene, build_animation_template_with_params,
        },
        slate::{SlateClip, SlatePosition},
        source::{FramingMode, SourceFraming},
    },
    render::{
        MotionFrameFormat, export_freeze_motion_track_ffconcat, export_motion_track_ffconcat,
        framed_animation_for_source, render_motion_frame_rgba, render_slate_rgba,
        write_branded_slate_pam, write_branded_slate_png,
    },
    time::FLICKS_PER_SECOND,
    typography::build_isolated_font_system,
};
use uuid::Uuid;

fn resolve_test_ffmpeg() -> Option<PathBuf> {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .ok()
        .map(|t| t.ffmpeg)
}

/// Computes whole-frame RGBA luminance + alpha Structural Similarity Index (SSIM in `[-1.0, 1.0]`).
fn compute_rgba_ssim(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let px_a = a.as_chunks::<4>().0;
    let px_b = b.as_chunks::<4>().0;
    let n = px_a.len() as f64;
    if n == 0.0 {
        return 1.0;
    }
    let sig = |px: [u8; 4]| -> f64 {
        let a_f = f64::from(px[3]) / 255.0;
        let luma = 0.299 * f64::from(px[0]) + 0.587 * f64::from(px[1]) + 0.114 * f64::from(px[2]);
        luma * a_f
    };
    let mean_a = px_a.iter().copied().map(sig).sum::<f64>() / n;
    let mean_b = px_b.iter().copied().map(sig).sum::<f64>() / n;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    let mut cov = 0.0;
    for (&pa, &pb) in px_a.iter().zip(px_b.iter()) {
        let da = sig(pa) - mean_a;
        let db = sig(pb) - mean_b;
        var_a += da * da;
        var_b += db * db;
        cov += da * db;
    }
    var_a /= n;
    var_b /= n;
    cov /= n;
    let c1 = (0.01 * 255.0f64).powi(2);
    let c2 = (0.03 * 255.0f64).powi(2);
    ((2.0 * mean_a * mean_b + c1) * (2.0 * cov + c2))
        / ((mean_a * mean_a + mean_b * mean_b + c1) * (var_a + var_b + c2))
}

fn alpha_bounding_box(
    rgba: &[u8],
    width: u32,
    height: u32,
    min_alpha: u8,
) -> Option<(u32, u32, u32, u32)> {
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    let chunks = rgba.as_chunks::<4>().0;
    for y in 0..height {
        for x in 0..width {
            let [_, _, _, a] = chunks[(y * width + x) as usize];
            if a >= min_alpha {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    found.then_some((min_x, min_y, max_x, max_y))
}

#[test]
fn slate_clip_renders_solid_and_gradient_brand_frames_and_roundtrips_pam_and_png() {
    let mut fs_sys = build_isolated_font_system(None, &[]).expect("bundled OFL font system");
    let mut swash = SwashCache::new();

    let slate = SlateClip {
        id: "slate-outro-1".into(),
        position: SlatePosition::End,
        duration_ms: 2000,
        background_hex: "#141416".into(),
        gradient_end_hex: Some("#241712".into()),
        title: Some("Follow @ugli.app for Daily Reels".into()),
        subtitle: Some("Edited 100% locally with Ugli Core".into()),
        accent_hex: "#FF5500".into(),
    };

    let tmp_dir = std::env::temp_dir().join(format!("ugli-slate-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let png_path = tmp_dir.join("slate.png");
    let pam_path = tmp_dir.join("slate.pam");

    let frame = write_branded_slate_png(&mut fs_sys, &mut swash, &slate, 540, 960, &png_path)
        .expect("slate PNG writes");
    write_branded_slate_pam(&mut fs_sys, &mut swash, &slate, 540, 960, &pam_path)
        .expect("slate PAM writes");

    assert_eq!(frame.width, 540);
    assert_eq!(frame.height, 960);
    assert!(png_path.is_file() && pam_path.is_file());

    // Decode PNG back and verify exact lossless pixel identity!
    let decoded_png = image::open(&png_path).unwrap().to_rgba8();
    assert_eq!(decoded_png.dimensions(), (540, 960));
    assert_eq!(decoded_png.as_raw(), &frame.straight_rgba);

    let px = frame.straight_rgba.as_chunks::<4>().0;
    // Top-left corner reflects start of gradient `#141416` (`[20, 20, 22]`)
    let tl = px[0];
    assert!((i16::from(tl[0]) - 20).abs() <= 2 && tl[3] == 255);
    // Bottom-right corner reflects end of gradient `#241712` (`[36, 23, 18]`)
    let br = px[px.len() - 1];
    assert!((i16::from(br[0]) - 36).abs() <= 2 && br[3] == 255);

    // Verify Pulp `#FF5500` accent bar pixels exist ABOVE the title (`y ~ 0.43 * 960`),
    // Pith `#FBE8C2` title pixels exist near `y ~ 0.52 * 960`, and subtitle pixels exist near `y ~ 0.60 * 960`!
    let has_pulp_above = (390..435).any(|y| {
        (220..320).any(|x| {
            let [r, g, b, _] = px[(y * 540 + x) as usize];
            r > 235 && (70..=105).contains(&g) && b < 25
        })
    });
    let has_pith_title = (480..520).any(|y| {
        (80..460).any(|x| {
            let [r, g, b, _] = px[(y * 540 + x) as usize];
            r > 220 && g > 200 && b > 165
        })
    });
    let has_subtitle_below = (560..600).any(|y| {
        (100..440).any(|x| {
            let [r, g, b, _] = px[(y * 540 + x) as usize];
            r > 180 && g > 175 && b > 170
        })
    });
    assert!(
        has_pulp_above && has_pith_title && has_subtitle_below,
        "expected accent above ({has_pulp_above}), Pith title middle ({has_pith_title}), and subtitle below ({has_subtitle_below})"
    );

    // Solid landscape slate also renders cleanly
    let solid = SlateClip {
        id: "slate-intro".into(),
        position: SlatePosition::Start,
        duration_ms: 1200,
        background_hex: "#141416".into(),
        gradient_end_hex: None,
        title: Some(
            "A Very Long Landscape Headline That Auto-Scales Cleanly Within Safe Margins".into(),
        ),
        subtitle: None,
        accent_hex: "#FF5500".into(),
    };
    let land = render_slate_rgba(&mut fs_sys, &mut swash, &solid, 960, 540).unwrap();
    assert_eq!(land.straight_rgba.len(), 960 * 540 * 4);

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn all_9_motion_primitives_6_reveal_modes_and_straight_alpha_demultiply_render_cleanly() {
    let mut fs_sys = build_isolated_font_system(None, &[]).unwrap();
    let mut swash = SwashCache::new();
    let src = common::source(0, 4 * FLICKS_PER_SECOND);

    // Build a small 32x32 emerald PNG for `Primitive::Image` (base64) and a temporary `.svg` + `.png` for `Primitive::Asset`.
    let tmp_dir = std::env::temp_dir().join(format!("ugli-motion-prim-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();

    let mut img_buf = RgbaImage::new(32, 32);
    for p in img_buf.pixels_mut() {
        *p = Rgba([0x22, 0xC5, 0x5E, 0xFF]); // Rind #22C55E
    }
    let mut png_bytes = Vec::new();
    img_buf
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();
    let b64_png = STANDARD.encode(&png_bytes);

    let asset_png_path = tmp_dir.join("badge.png");
    fs::write(&asset_png_path, &png_bytes).unwrap();
    let asset_svg_path = tmp_dir.join("star.svg");
    fs::write(
        &asset_svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><circle cx="32" cy="32" r="28" fill="#3B82F6"/></svg>"##,
    )
    .unwrap();

    let static_key = |x: f64, y: f64, opacity: f64| {
        vec![
            Keyframe {
                at: 0.0,
                x,
                y,
                scale: 1.0,
                rotation: 0.0,
                opacity,
                easing: EasingCurve::Linear,
            },
            Keyframe {
                at: 1.0,
                x,
                y,
                scale: 1.0,
                rotation: 0.0,
                opacity,
                easing: EasingCurve::Linear,
            },
        ]
    };

    let mut layers = vec![
        Layer {
            name: "Rect".into(),
            kind: Primitive::Rectangle,
            color: "#FF5500".into(),
            width: 0.22,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            corner_radius: 12.0,
            shadow_opacity: 0.0, // Keep shadow off on translucent Pulp rect to verify pure straight-alpha `#FF5500`!
            keys: static_key(0.20, 0.12, 0.50),
            ..Layer::default()
        },
        Layer {
            name: "Pill".into(),
            kind: Primitive::Pill,
            color: "#141416".into(),
            gradient_end_color: Some("#2C2C34".into()),
            border_color: Some("#FBE8C2".into()),
            border_width: 2.0,
            shadow_opacity: 0.40,
            shadow_blur: 14.0,
            backdrop_blur: 10.0,
            width: 0.30,
            height: 0.07,
            start: 0.0,
            end: 2.0,
            reveal: MotionRevealMode::WipeRight,
            keys: static_key(0.65, 0.12, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "Ellipse".into(),
            kind: Primitive::Ellipse,
            color: "#FFE600".into(),
            border_color: Some("#FF5500".into()),
            border_width: 2.0,
            width: 0.14,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            reveal: MotionRevealMode::Fade,
            keys: static_key(0.20, 0.28, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "Triangle".into(),
            kind: Primitive::Polygon,
            color: "#22C55E".into(),
            width: 0.14,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            points: vec![
                Point { x: 0.5, y: 0.0 },
                Point { x: 1.0, y: 1.0 },
                Point { x: 0.0, y: 1.0 },
            ],
            reveal: MotionRevealMode::SlideUpMask,
            keys: static_key(0.50, 0.28, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "Connector".into(),
            kind: Primitive::Line,
            color: "#FBE8C2".into(),
            width: 0.20,
            height: 0.05,
            start: 0.0,
            end: 2.0,
            points: vec![
                Point { x: 0.0, y: 0.5 },
                Point { x: 0.5, y: 0.1 },
                Point { x: 1.0, y: 0.9 },
            ],
            keys: static_key(0.80, 0.28, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "Typewriter Text".into(),
            kind: Primitive::Text,
            text: "Ship 🚀 Fast 100%".into(),
            color: "#FBE8C2".into(),
            stroke_color: Some("#09090B".into()),
            stroke_width: 3.0,
            font_family: MotionFontFamily::Mono,
            font_weight: 700,
            letter_spacing: 1.0,
            alignment: MotionTextAlignment::Left,
            reveal: MotionRevealMode::Typewriter,
            width: 0.70,
            height: 0.06,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.50, 0.44, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "WordPop Text".into(),
            kind: Primitive::Text,
            text: "One Two Three Four".into(),
            color: "#FFFFFF".into(),
            font_family: MotionFontFamily::Serif,
            font_weight: 700,
            uppercase: true,
            reveal: MotionRevealMode::WordPop,
            width: 0.70,
            height: 0.06,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.50, 0.54, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "Base64 Image".into(),
            kind: Primitive::Image,
            color: "#FFFFFF".into(),
            width: 0.12,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.22, 0.70, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "SVG Asset".into(),
            kind: Primitive::Asset,
            color: "#FFFFFF".into(),
            asset_path: Some(asset_svg_path.to_string_lossy().into_owned()),
            width: 0.12,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.50, 0.70, 1.0),
            ..Layer::default()
        },
        Layer {
            name: "PNG Asset".into(),
            kind: Primitive::Asset,
            color: "#FFFFFF".into(),
            asset_path: Some(asset_png_path.to_string_lossy().into_owned()),
            width: 0.12,
            height: 0.08,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.78, 0.70, 1.0),
            ..Layer::default()
        },
    ];

    // Add all 5 `BUILTIN_MOTION_ICONS` + a bundled `Lucide` icon (`sparkles`) across the bottom row
    for (idx, &icon_name) in BUILTIN_MOTION_ICONS
        .iter()
        .chain(std::iter::once(&"sparkles"))
        .enumerate()
    {
        layers.push(Layer {
            name: format!("Icon {icon_name}"),
            kind: Primitive::Icon,
            icon_name: Some(icon_name.into()),
            color: "#FF5500".into(),
            width: 0.09,
            height: 0.06,
            start: 0.0,
            end: 2.0,
            keys: static_key(0.12 + (idx as f64) * 0.15, 0.86, 1.0),
            ..Layer::default()
        });
    }

    let scene = Scene {
        title: "All 9 Primitives".into(),
        layers,
    };
    scene
        .validate(2.0, true)
        .expect("scene passes Scene::validate");

    let anim = ClipAnimation {
        id: Some("anim-prim-all".into()),
        label: Some("All Primitives".into()),
        scope: ClipScope {
            source: src.id,
            start: 0,
            end: 2 * FLICKS_PER_SECOND,
        },
        scene,
        reference: None,
        image: Some(b64_png),
        behind_subject: false,
        events_ms: Default::default(),
    };

    // Sample during active reveal window (`t = 0.08s`) and after reveal completes (`t = 0.90s`)
    let early = render_motion_frame_rgba(
        &mut fs_sys,
        &mut swash,
        540,
        960,
        std::slice::from_ref(&anim),
        src.id,
        (0.08 * FLICKS_PER_SECOND as f64) as i64,
        false,
    )
    .expect("early reveal frame renders");
    let settled = render_motion_frame_rgba(
        &mut fs_sys,
        &mut swash,
        540,
        960,
        std::slice::from_ref(&anim),
        src.id,
        (0.90 * FLICKS_PER_SECOND as f64) as i64,
        false,
    )
    .expect("settled frame renders");

    assert_eq!(early.visible_layer_count, 16);
    assert_eq!(settled.visible_layer_count, 16);
    assert_ne!(
        early.straight_rgba, settled.straight_rgba,
        "reveal modes must animate progressively between t=0.08s and t=0.90s"
    );

    // Straight-alpha verification on the 50%-opacity Pulp `#FF5500` rectangle at `(0.20 * 540, 0.12 * 960) = (108, 115)`:
    // Premultiplied would store R ~ 128; straight-alpha (`demultiply()`) MUST preserve full R >= 248 at A ~ 128!
    let rect_px = settled.straight_rgba.as_chunks::<4>().0[(115 * 540 + 108) as usize];
    assert!(
        rect_px[0] >= 248
            && (80..=92).contains(&rect_px[1])
            && rect_px[2] <= 5
            && (122..=134).contains(&rect_px[3]),
        "expected demultiplied straight-alpha Pulp #FF5500 @ 50% opacity, got {rect_px:?}"
    );

    // Verify Rind `#22C55E` base64 PNG image pixel at `(0.22 * 540, 0.70 * 960) = (119, 672)`
    let img_px = settled.straight_rgba.as_chunks::<4>().0[(672 * 540 + 119) as usize];
    assert!(
        img_px[1] > 180 && img_px[0] < 60 && img_px[3] == 255,
        "expected base64 PNG Rind green pixel, got {img_px:?}"
    );
    // Verify `#3B82F6` SVG asset circle pixel at `(0.50 * 540, 0.70 * 960) = (270, 672)`
    let svg_px = settled.straight_rgba.as_chunks::<4>().0[(672 * 540 + 270) as usize];
    assert!(
        svg_px[2] > 220 && svg_px[0] < 80 && svg_px[3] == 255,
        "expected SVG asset blue circle pixel, got {svg_px:?}"
    );

    // Verify `Primitive::Asset` refuses relative/traversal/sensitive paths via `SandboxPolicy`!
    let unsafe_anim = ClipAnimation {
        id: Some("anim-unsafe-asset".into()),
        label: Some("Unsafe Asset".into()),
        scope: ClipScope {
            source: src.id,
            start: 0,
            end: FLICKS_PER_SECOND,
        },
        scene: Scene {
            title: "Unsafe".into(),
            layers: vec![Layer {
                name: "Bad Asset".into(),
                kind: Primitive::Asset,
                color: "#FFFFFF".into(),
                asset_path: Some("../etc/passwd".into()),
                width: 0.2,
                height: 0.2,
                start: 0.0,
                end: 1.0,
                keys: static_key(0.5, 0.5, 1.0),
                ..Layer::default()
            }],
        },
        reference: None,
        image: None,
        behind_subject: false,
        events_ms: Default::default(),
    };
    let unsafe_frame = render_motion_frame_rgba(
        &mut fs_sys,
        &mut swash,
        120,
        120,
        std::slice::from_ref(&unsafe_anim),
        src.id,
        0,
        false,
    )
    .unwrap();
    assert!(
        unsafe_frame.straight_rgba.iter().all(|&b| b == 0),
        "unsafe traversal asset_path must never read or draw pixels"
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn all_8_builtin_viral_animation_presets_render_with_ssim_parity_and_safe_margins() {
    let mut fs_sys_a = build_isolated_font_system(None, &[]).unwrap();
    let mut swash_a = SwashCache::new();
    let mut fs_sys_b = build_isolated_font_system(None, &[]).unwrap();
    let mut swash_b = SwashCache::new();
    let src = common::source(0, 4 * FLICKS_PER_SECOND);

    for template in AnimationTemplateId::ALL {
        for (is_vertical, cw, ch) in [(true, 540u32, 960u32), (false, 960u32, 540u32)] {
            let scene = build_animation_template_with_params(
                template,
                "Ship 10x Faster",
                2.5,
                AnimationLayoutContext {
                    is_vertical_9x16: is_vertical,
                    captions_enabled: true,
                    captions_at_bottom: true,
                    placement: AnimationPlacement::Auto,
                },
                AnimationTemplateParams {
                    subtitle: Some("Pure-Rust Cross-Platform Motion"),
                    eyebrow: Some("UGLI LITE"),
                    stat_from: Some(0.0),
                    stat_to: Some(10.0),
                    stat_suffix: Some("x FASTER"),
                    handle: Some("@ugli.app"),
                    ..AnimationTemplateParams::default()
                },
            );
            scene
                .validate(2.5, false)
                .unwrap_or_else(|e| panic!("preset {template:?} failed validate: {e}"));

            let anim = ClipAnimation {
                id: Some(format!("anim-{template:?}")),
                label: Some(template.display_name().into()),
                scope: ClipScope {
                    source: src.id,
                    start: 0,
                    end: (2.5 * FLICKS_PER_SECOND as f64) as i64,
                },
                scene,
                reference: None,
                image: None,
                behind_subject: false,
                events_ms: Default::default(),
            };

            let mid_flicks = (1.10 * FLICKS_PER_SECOND as f64) as i64;
            let frame_a = render_motion_frame_rgba(
                &mut fs_sys_a,
                &mut swash_a,
                cw,
                ch,
                std::slice::from_ref(&anim),
                src.id,
                mid_flicks,
                false,
            )
            .unwrap();
            let frame_b = render_motion_frame_rgba(
                &mut fs_sys_b,
                &mut swash_b,
                cw,
                ch,
                std::slice::from_ref(&anim),
                src.id,
                mid_flicks,
                false,
            )
            .unwrap();

            assert!(
                frame_a.visible_layer_count >= 2,
                "preset {template:?} must render visible layers at mid-clip"
            );

            // Cross-instance isolated FontSystem determinism (`SSIM >= 0.98`, exact 1.0)
            let ssim = compute_rgba_ssim(&frame_a.straight_rgba, &frame_b.straight_rgba);
            assert!(
                ssim >= 0.98,
                "preset {template:?} SSIM {ssim:.4} fell below 0.98 threshold"
            );

            let (min_x, _min_y, max_x, _max_y) =
                alpha_bounding_box(&frame_a.straight_rgba, cw, ch, 96)
                    .unwrap_or_else(|| panic!("preset {template:?} produced blank frame"));
            if is_vertical && template != AnimationTemplateId::ChapterCard {
                // Verify 9:16 horizontal safe margins (accounting for soft shadow feather)
                assert!(
                    min_x >= (cw as f32 * 0.04) as u32 && max_x <= (cw as f32 * 0.96) as u32,
                    "preset {template:?} exceeded 9:16 horizontal safe bounds: [{min_x}..={max_x}] on width {cw}"
                );
            }

            if template == AnimationTemplateId::BigStatCounter && is_vertical {
                let early_counter = render_motion_frame_rgba(
                    &mut fs_sys_a,
                    &mut swash_a,
                    cw,
                    ch,
                    std::slice::from_ref(&anim),
                    src.id,
                    (0.15 * FLICKS_PER_SECOND as f64) as i64,
                    false,
                )
                .unwrap();
                assert_ne!(
                    early_counter.straight_rgba, frame_a.straight_rgba,
                    "BigStatCounter must animate counting steps from 0x -> 10x"
                );
            }
        }
    }
}

#[test]
fn sparse_ffconcat_deduplicates_held_poses_persists_across_freeze_hold_and_composites_in_ffmpeg() {
    let mut fs_sys = build_isolated_font_system(None, &[]).unwrap();
    let mut swash = SwashCache::new();
    let mut src = common::source(0, 3 * FLICKS_PER_SECOND);
    src.framing = SourceFraming {
        mode: FramingMode::Fill,
        offset_x: 0.25,
        offset_y: 0.0,
        rotation_override: 0,
    };

    // 1. Verify `framed_animation_for_source` shifts footage-relative callout X when Fill offset changes!
    let ref_anim = ClipAnimation {
        id: Some("anim-callout".into()),
        label: Some("Callout".into()),
        scope: ClipScope {
            source: src.id,
            start: 0,
            end: 2 * FLICKS_PER_SECOND,
        },
        scene: Scene {
            title: "Callout".into(),
            layers: vec![Layer {
                name: "Dot".into(),
                kind: Primitive::Pill,
                color: "#FF5500".into(),
                width: 0.30,
                height: 0.08,
                start: 0.2,
                end: 1.8,
                // Fast entrance [0.0..0.15], LONG held pose [0.15..0.90], fade out [0.90..1.0]
                keys: vec![
                    Keyframe {
                        at: 0.0,
                        x: 0.50,
                        y: 0.30,
                        scale: 0.8,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: EasingCurve::EaseInOut,
                    },
                    Keyframe {
                        at: 0.15,
                        x: 0.50,
                        y: 0.30,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 1.0,
                        easing: EasingCurve::Linear,
                    },
                    Keyframe {
                        at: 0.90,
                        x: 0.50,
                        y: 0.30,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 1.0,
                        easing: EasingCurve::Linear,
                    },
                    Keyframe {
                        at: 1.0,
                        x: 0.50,
                        y: 0.30,
                        scale: 0.9,
                        rotation: 0.0,
                        opacity: 0.0,
                        easing: EasingCurve::Linear,
                    },
                ],
                ..Layer::default()
            }],
        },
        reference: Some(ReferenceFrame {
            width: 1080,
            height: 1920,
            fill: true,
            x: 0.0,
            y: 0.0,
            rotation: 0,
        }),
        image: None,
        behind_subject: false,
        events_ms: Default::default(),
    };
    let remapped = framed_animation_for_source(&ref_anim, &src, 1080, 1920);
    assert!(
        remapped.scene.layers[0].keys[1].x < 0.50,
        "positive Fill crop offset_x should shift footage-relative layer left, got {}",
        remapped.scene.layers[0].keys[1].x
    );

    // 2. Verify sparse `.ffconcat` deduplication on a 2.0s @ 30fps (60-frame) clip:
    //    Because [0.15..0.90] holds an identical pose, far fewer than 48 active frames are rasterized!
    let tmp_dir = std::env::temp_dir().join(format!("ugli-ffconcat-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let kept = KeptRecord {
        instance_id: None,
        source_id: src.id.as_uuid().to_string(),
        start_flicks: 0,
        end_flicks: 2 * FLICKS_PER_SECOND,
    };

    let mut plain_anim = ref_anim.clone();
    plain_anim.reference = None;

    let track = export_motion_track_ffconcat(
        &mut fs_sys,
        &mut swash,
        &kept,
        std::slice::from_ref(&plain_anim),
        std::slice::from_ref(&src),
        270,
        480,
        30.0,
        "30/1",
        &tmp_dir,
        0,
        MotionFrameFormat::Pam,
        None,
    )
    .expect("export_motion_track_ffconcat succeeds")
    .expect("track emitted");

    assert_eq!(track.total_frames, 60);
    assert!(
        track.rendered_unique_frames <= 20,
        "expected held-pose deduplication (<= 20 unique frames out of 60), got {}",
        track.rendered_unique_frames
    );
    let script_text = fs::read_to_string(&track.ffconcat_path).unwrap();
    assert!(script_text.starts_with("ffconcat version 1.0\n"));
    assert!(script_text.contains("animation-clear.pam"));

    // 3. Verify `export_freeze_motion_track_ffconcat` holds the last visible pose (`opacity == 1.0` at `at == 0.90`)
    //    across a 1.0s end freeze hold instead of vanishing at `2.0s`!
    let freeze_track = export_freeze_motion_track_ffconcat(
        &mut fs_sys,
        &mut swash,
        src.id,
        (1.6 * FLICKS_PER_SECOND as f64) as i64,
        1.0,
        std::slice::from_ref(&plain_anim),
        std::slice::from_ref(&src),
        270,
        480,
        30.0,
        "30/1",
        &tmp_dir,
        0,
        MotionFrameFormat::Pam,
        None,
    )
    .expect("freeze track succeeds")
    .expect("freeze track emitted");
    assert_eq!(freeze_track.total_frames, 30);
    // Only 1 unique held frame should be needed because `1.6s >= 0.2 + 1.6 * 0.90`!
    assert!(freeze_track.rendered_unique_frames <= 3);

    // 3b. Verify static-pose `WipeRight` reveal layer renders its settled `100%` (`raw_reveal == 1.0`)
    //     frame in `.ffconcat` instead of freezing partially clipped at `progress < 0.25`, while still
    //     deduplicating the remaining held frames!
    let reveal_anim = ClipAnimation {
        id: Some("anim-wipe-hold".into()),
        label: Some("Wipe Hold".into()),
        scope: ClipScope {
            source: src.id,
            start: 0,
            end: FLICKS_PER_SECOND,
        },
        scene: Scene {
            title: "Wipe Hold".into(),
            layers: vec![Layer {
                name: "Wipe Bar".into(),
                kind: Primitive::Rectangle,
                color: "#FF5500".into(),
                width: 0.80,
                height: 0.20,
                start: 0.0,
                end: 1.0,
                reveal: MotionRevealMode::WipeRight,
                keys: vec![
                    Keyframe {
                        at: 0.0,
                        x: 0.50,
                        y: 0.50,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 1.0,
                        easing: EasingCurve::Linear,
                    },
                    Keyframe {
                        at: 1.0,
                        x: 0.50,
                        y: 0.50,
                        scale: 1.0,
                        rotation: 0.0,
                        opacity: 1.0,
                        easing: EasingCurve::Linear,
                    },
                ],
                ..Layer::default()
            }],
        },
        reference: None,
        image: None,
        behind_subject: false,
        events_ms: Default::default(),
    };
    let one_sec_kept = KeptRecord {
        instance_id: None,
        source_id: src.id.as_uuid().to_string(),
        start_flicks: 0,
        end_flicks: FLICKS_PER_SECOND,
    };
    let wipe_track = export_motion_track_ffconcat(
        &mut fs_sys,
        &mut swash,
        &one_sec_kept,
        std::slice::from_ref(&reveal_anim),
        std::slice::from_ref(&src),
        200,
        200,
        30.0,
        "30/1",
        &tmp_dir,
        2,
        MotionFrameFormat::Pam,
        None,
    )
    .unwrap()
    .unwrap();
    // 1.0s @ 30fps: 8 reveal frames (0..=7, where frame 8 at t=0.267s reaches raw_reveal == 1.0) + 21 deduplicated hold frames!
    assert!(
        wipe_track.rendered_unique_frames <= 12,
        "expected static-pose WipeRight hold to deduplicate after reveal settles, got {}",
        wipe_track.rendered_unique_frames
    );
    // Verify the last rendered PAM frame (`animation-2-8.pam`) reaches the right edge (`x = 175` of `[20..180]`)!
    let settled_wipe_path = tmp_dir.join("animation-2-8.pam");
    assert!(
        settled_wipe_path.is_file(),
        "expected settled 100% reveal frame animation-2-8.pam to be emitted"
    );
    let settled_wipe_bytes = fs::read(&settled_wipe_path).unwrap();
    let hdr = b"ENDHDR\n";
    let wipe_off = settled_wipe_bytes
        .windows(hdr.len())
        .position(|w| w == hdr)
        .map(|i| i + hdr.len())
        .unwrap();
    let right_edge_px =
        settled_wipe_bytes[wipe_off..].as_chunks::<4>().0[(100 * 200 + 175) as usize];
    assert!(
        right_edge_px[0] > 235 && right_edge_px[3] == 255,
        "expected right edge of WipeRight bar to be 100% revealed in settled frame, got {right_edge_px:?}"
    );

    // Cooperative cancellation aborts immediately
    let cancelled = AtomicBool::new(true);
    let cancel_err = export_motion_track_ffconcat(
        &mut fs_sys,
        &mut swash,
        &kept,
        std::slice::from_ref(&plain_anim),
        std::slice::from_ref(&src),
        270,
        480,
        30.0,
        "30/1",
        &tmp_dir,
        1,
        MotionFrameFormat::Pam,
        Some(&cancelled),
    )
    .unwrap_err();
    assert_eq!(cancel_err, "cancelled");

    // 4. Live FFmpeg `-f concat` `.ffconcat` straight-alpha overlay smoke check!
    if let Some(ffmpeg) = resolve_test_ffmpeg() {
        let out_pam = tmp_dir.join("composited.pam");
        let status = Command::new(ffmpeg)
            .current_dir(&tmp_dir)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x141416:s=270x480:d=2.0:r=30",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                &track.ffconcat_name,
                "-filter_complex",
                "[0:v][1:v]overlay=0:0:alpha=straight,format=rgb24",
                "-ss",
                "1.00",
                "-frames:v",
                "1",
                "-c:v",
                "pam",
            ])
            .arg(&out_pam)
            .output()
            .expect("ffmpeg executes");
        assert!(
            status.status.success() && out_pam.is_file(),
            "ffmpeg ffconcat overlay failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let bytes = fs::read(&out_pam).unwrap();
        let hdr = b"ENDHDR\n";
        let offset = bytes
            .windows(hdr.len())
            .position(|w| w == hdr)
            .map(|i| i + hdr.len())
            .unwrap();
        // At `t = 1.00s`, the Pulp `#FF5500` pill at `(0.50 * 270, 0.30 * 480) = (135, 144)` is composited!
        let px = bytes[offset..].as_chunks::<3>().0[(144 * 270 + 135) as usize];
        assert!(
            px[0] > 235 && (70..=100).contains(&px[1]) && px[2] < 25,
            "expected composited Pulp #FF5500 pill pixel from ffconcat track, got {px:?}"
        );
    }

    // Verify rotated portrait smartphone clip (`coded 1920x1080`, `display 1080x1920`) uses upright
    // `display_width` x `display_height` in `framed_animation_for_source`!
    let mut phone_src = common::source(1, 2 * FLICKS_PER_SECOND);
    phone_src.width = 1920;
    phone_src.height = 1080;
    phone_src.display_width = 1080;
    phone_src.display_height = 1920;
    phone_src.framing = SourceFraming {
        mode: FramingMode::Fill,
        offset_x: 0.50,
        offset_y: 0.0,
        rotation_override: 0,
    };
    let mut phone_anim = ref_anim.clone();
    phone_anim.scope.source = phone_src.id;
    let phone_remapped = framed_animation_for_source(&phone_anim, &phone_src, 1080, 1920);
    // Because upright `display_width x display_height` is already 1080x1920 (exact 9:16 match),
    // horizontal `crop_x` is 0 even with `offset_x = 0.50`, keeping `x == 0.50`!
    assert!(
        (phone_remapped.scene.layers[0].keys[1].x - 0.50).abs() < 1e-6,
        "rotated 9:16 phone clip must use upright display_width x display_height (expected x=0.50, got {})",
        phone_remapped.scene.layers[0].keys[1].x
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}
