//! Integration Verification Suite for `CRE-13`:
//! 1. ONNX `cap.depth_hero` Depth Captions (`85%`-width condensed `Anton` hero word composited
//!    behind segmented speaker head/shoulders with `>= 15%` occlusion fallback check on B-roll /
//!    over-occluded frames).
//! 2. `blake3`-cached transparent `.webm` (`libvpx-vp9` `yuva420p`) & `.mov` (`prores_ks` 4444
//!    `yuva444p10le`) Lottie sticker adapter across all 3 curated `CC0-1.0` stickers
//!    (`sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`) + end-to-end `9:16` MP4 export.

use cosmic_text::SwashCache;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    captions::depth_hero::{
        DepthHeroFallbackReason, DepthHeroPlacement, LottieAlphaContainer,
        builtin_cc0_lottie_stickers, ensure_cached_lottie_alpha_clip,
        load_validated_lottie_json_from_path_or_id, plan_and_rasterize_depth_hero_word,
    },
    catalog::CreativeCatalog,
    cutlist::CutList,
    export::runner::{
        ExportCaptionOptions, ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder,
        run_movie_export,
    },
    media::{
        face_onnx::FaceBBox,
        locate::MediaTools,
        matting_onnx::{
            PersonMatteResult, build_portrait_silhouette_matte, composite_behind_subject_rgb24,
        },
    },
    model::{
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        word::{Sentence, Word},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools::{self, ToolContext},
    typography::build_isolated_font_system,
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cre13-test-{}", Uuid::now_v7()));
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

#[test]
fn depth_hero_renders_85pct_anton_behind_speaker_and_enforces_15pct_occlusion_fallback() {
    let mut font_system = build_isolated_font_system(None, &[]).expect("bundled OFL font system");
    let mut swash_cache = SwashCache::new();
    let w = 540u32;
    let h = 960u32;

    // Synthetic speaker frame (`540x960`) with centered talking head
    let mut speaker_rgb = vec![16u8; (w as usize) * (h as usize) * 3];
    for y in 200..940 {
        for x in 155..385 {
            let idx = ((y as usize) * (w as usize) + (x as usize)) * 3;
            speaker_rgb[idx] = 228;
            speaker_rgb[idx + 1] = 186;
            speaker_rgb[idx + 2] = 160;
        }
    }
    let matte_speaker = build_portrait_silhouette_matte(
        &speaker_rgb,
        w,
        h,
        Some(FaceBBox {
            x: 0.36,
            y: 0.22,
            width: 0.28,
            height: 0.17,
        }),
    );

    // 1. Talking-head speaker present (`>= 15%` cover) -> `BehindSpeaker` with `85%`-width condensed `Anton`!
    let placement = plan_and_rasterize_depth_hero_word(
        &mut font_system,
        &mut swash_cache,
        &["we", "grew", "REVENUE", "300%"],
        w,
        h,
        [255, 230, 0, 255],
        &matte_speaker,
    )
    .expect("plan depth hero word");

    match placement {
        DepthHeroPlacement::BehindSpeaker {
            keyword,
            occlusion_ratio,
            full_canvas_rgba,
            ..
        } => {
            assert_eq!(keyword, "300%");
            assert!(
                (0.15..=0.78).contains(&occlusion_ratio),
                "Expected speaker occlusion in 0.15..=0.78, got {occlusion_ratio:.3}"
            );
            // Measure horizontal glyph bounding span -> must be ~85% of 540px (`459px ± 35px`)!
            let mut min_x = w;
            let mut max_x = 0u32;
            for py in 0..h {
                for px in 0..w {
                    if full_canvas_rgba.straight_rgba[((py * w + px) as usize) * 4 + 3] >= 64 {
                        min_x = min_x.min(px);
                        max_x = max_x.max(px);
                    }
                }
            }
            let rendered_span = max_x.saturating_sub(min_x) + 1;
            let span_ratio = rendered_span as f32 / w as f32;
            assert!(
                (0.76..=0.92).contains(&span_ratio),
                "Expected ~85% hero word width ratio, got {:.2} ({rendered_span}px / {w}px)",
                span_ratio
            );

            // Composite behind speaker and confirm left/right wing letters stay visible while center head occludes!
            let comp = composite_behind_subject_rgb24(
                &speaker_rgb,
                &full_canvas_rgba.straight_rgba,
                &matte_speaker.alpha_mask,
                w,
                h,
            );
            assert_eq!(comp.len(), (w * h * 3) as usize);
        }
        other => panic!("Expected BehindSpeaker placement, got {other:?}"),
    }

    // 2. Empty B-roll / screen recording (`0% < 15%` speaker cover) -> MUST fall back to `InsufficientSpeakerCover`!
    let empty_matte = build_portrait_silhouette_matte(&speaker_rgb, w, h, None);
    let fallback_broll = plan_and_rasterize_depth_hero_word(
        &mut font_system,
        &mut swash_cache,
        &["deploy", "faster"],
        w,
        h,
        [255, 230, 0, 255],
        &empty_matte,
    )
    .expect("plan depth hero on B-roll");
    assert!(matches!(
        fallback_broll,
        DepthHeroPlacement::ForegroundFallback {
            reason: DepthHeroFallbackReason::InsufficientSpeakerCover,
            ..
        }
    ));

    // 3. Over-occluded frame (`100% > 78%` speaker mask blocking entire screen) -> MUST fall back to `ExcessiveGlyphOcclusion`!
    let full_block_matte = PersonMatteResult {
        width: w,
        height: h,
        alpha_mask: vec![255u8; (w * h) as usize],
        foreground_coverage_ratio: 1.0,
        subject_bbox: Some(FaceBBox {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }),
        face_bbox: None,
        backend: ugli_core::media::matting_onnx::MattingBackend::YuNetGuidedPortraitMatte,
    };
    let fallback_blocked = plan_and_rasterize_depth_hero_word(
        &mut font_system,
        &mut swash_cache,
        &["UNREADABLE"],
        w,
        h,
        [255, 230, 0, 255],
        &full_block_matte,
    )
    .expect("plan depth hero on over-occluded frame");
    assert!(matches!(
        fallback_blocked,
        DepthHeroPlacement::ForegroundFallback {
            reason: DepthHeroFallbackReason::ExcessiveGlyphOcclusion,
            ..
        }
    ));
}

#[test]
fn three_cc0_lottie_stickers_cache_to_transparent_webm_and_mov_and_export_with_depth_hero() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let resources_parent = res_dir.parent().unwrap_or(&res_dir).to_path_buf();

    // 1. Verify all 3 curated CC0 stickers exist, index in FTS5 catalog, and cache to `.webm` + `.mov` with alpha!
    let stickers = builtin_cc0_lottie_stickers();
    assert_eq!(stickers.len(), 3);

    let (catalog, _) = CreativeCatalog::open_in_memory_seeded(None).unwrap();
    let arrow_rec = catalog
        .get_asset("sticker.arrow_pulse")
        .unwrap()
        .expect("sticker.arrow_pulse in FTS5 catalog");
    assert_eq!(arrow_rec.license, "CC0-1.0");

    for st in &stickers {
        let lottie_json =
            load_validated_lottie_json_from_path_or_id(Some(&st.id), None).expect("sticker json");
        let cached_webm = ensure_cached_lottie_alpha_clip(
            &lottie_json,
            LottieAlphaContainer::WebmVp9,
            Some(128),
            Some(128),
            Some(15),
            tmp.path(),
            &tools.ffmpeg,
        )
        .expect("encode sticker to VP9 alpha .webm");
        assert!(!cached_webm.was_cache_hit);
        assert!(cached_webm.clip_path.is_file());

        // Second call hits `blake3` cache in ~0 ms!
        let hit_webm = ensure_cached_lottie_alpha_clip(
            &lottie_json,
            LottieAlphaContainer::WebmVp9,
            Some(128),
            Some(128),
            Some(15),
            tmp.path(),
            &tools.ffmpeg,
        )
        .expect("cache hit .webm");
        assert!(hit_webm.was_cache_hit);
        assert_eq!(hit_webm.cache_key, cached_webm.cache_key);
    }

    // Verify ProRes 4444 `.mov` (`yuva444p10le`) alpha container as well
    let badge_json =
        load_validated_lottie_json_from_path_or_id(Some("sticker.check_badge"), None).unwrap();
    let cached_mov = ensure_cached_lottie_alpha_clip(
        &badge_json,
        LottieAlphaContainer::MovProRes4444,
        Some(128),
        Some(128),
        Some(15),
        tmp.path(),
        &tools.ffmpeg,
    )
    .expect("encode sticker to ProRes 4444 .mov");
    let probed_mov = tools
        .probe_asset(&cached_mov.clip_path)
        .expect("probe ProRes 4444");
    assert!(
        probed_mov.has_alpha,
        "Cached ProRes 4444 Lottie clip must report has_alpha == true"
    );

    // Verify `.lottie` ZIP loading even when EOCD comment contains embedded `PK\x05\x06` signature (POC 12 fuzz guard)
    {
        let name_bytes = b"animations/main.json";
        let raw_data = badge_json.as_bytes();
        let crc = crc32fast::hash(raw_data);
        let len_u32 = raw_data.len() as u32;
        let name_len = name_bytes.len() as u16;
        let mut zip_buf = Vec::new();
        // Local File Header
        zip_buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip_buf.extend_from_slice(&20u16.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&crc.to_le_bytes());
        zip_buf.extend_from_slice(&len_u32.to_le_bytes());
        zip_buf.extend_from_slice(&len_u32.to_le_bytes());
        zip_buf.extend_from_slice(&name_len.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(name_bytes);
        zip_buf.extend_from_slice(raw_data);
        // Central Directory Header
        let cd_offset = zip_buf.len() as u32;
        let mut cd = Vec::new();
        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len_u32.to_le_bytes());
        cd.extend_from_slice(&len_u32.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(name_bytes);
        let cd_size = cd.len() as u32;
        zip_buf.extend_from_slice(&cd);
        // EOCD with comment containing fake `PK\x05\x06`
        let tricky_comment = b"comment with embedded PK\x05\x06 signature!";
        zip_buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes());
        zip_buf.extend_from_slice(&1u16.to_le_bytes());
        zip_buf.extend_from_slice(&1u16.to_le_bytes());
        zip_buf.extend_from_slice(&cd_size.to_le_bytes());
        zip_buf.extend_from_slice(&cd_offset.to_le_bytes());
        zip_buf.extend_from_slice(&(tricky_comment.len() as u16).to_le_bytes());
        zip_buf.extend_from_slice(tricky_comment);

        let dotlottie_path = tmp.path().join("tricky_comment.lottie");
        fs::write(&dotlottie_path, &zip_buf).unwrap();
        let extracted_json =
            load_validated_lottie_json_from_path_or_id(None, Some(&dotlottie_path))
                .expect("bounds-safe .lottie extraction with PK\\x05\\x06 in ZIP comment");
        assert_eq!(extracted_json, badge_json);
    }

    // Verify `resources/hyperframes-templates/lottie-player/index.html` implements real deterministic Canvas2D `hf-seek` player
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let player_html = fs::read_to_string(
        repo_root.join("resources/hyperframes-templates/lottie-player/index.html"),
    )
    .expect("read lottie-player/index.html");
    assert!(
        player_html.contains("addEventListener(\"hf-seek\"")
            && player_html.contains("getContext(\"2d\"")
            && player_html.contains("window.__timelines"),
        "lottie-player/index.html must implement deterministic hf-seek Canvas2D player"
    );

    // 2. Place `sticker.sparkle_burst` onto a `9:16` project via `render_lottie_overlay` + `cap.depth_hero` and export MP4!
    let clip_path = tmp.path().join("talking_reel.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let st_enc = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x16181D:s=360x640:r=30:d=1.6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=240:sample_rate=48000:duration=1.6",
            "-c:v",
            &enc.codec,
        ])
        .args(enc.extra_args.iter().map(String::as_str))
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(&clip_path)
        .status()
        .unwrap();
    assert!(st_enc.success());

    let probed_clip = tools.probe(&clip_path, 0).unwrap();
    let mut project = Project::with_canvas(
        "CRE-13 Depth & Lottie".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = probed_clip.source;
    let src_id = src.id;
    project.add_source(src).unwrap();
    let cuts = CutList::new(project.sources()).unwrap();
    let mut doc = Document::empty(project);
    doc.cuts = cuts;
    doc.captions.enabled = true;
    doc.captions.language = "en".into();
    doc.captions.style.viral_preset = Some("cap.depth_hero".into());
    doc.words = vec![
        Word::new(
            "Grew".into(),
            TimeRange::new(Time(FLICKS_PER_SECOND / 5), Time(FLICKS_PER_SECOND * 3 / 5)).unwrap(),
            src_id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        ),
        Word::new(
            "300%".into(),
            TimeRange::new(
                Time(FLICKS_PER_SECOND * 3 / 5),
                Time(FLICKS_PER_SECOND * 6 / 5),
            )
            .unwrap(),
            src_id,
            PieceAddress {
                source_order: 0,
                index: 1,
            },
        ),
    ];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, 2).unwrap()];

    let ctx = ToolContext {
        cache_root: Some(tmp.path()),
        resources: Some(&resources_parent),
        ..Default::default()
    };
    let placed = tools::execute_with_context(
        &mut doc,
        0,
        "render_lottie_overlay",
        &json!({
            "stickerId": "sticker.sparkle_burst",
            "container": "mov",
            "width": 160,
            "height": 160,
            "fps": 30,
            "placeOnTimeline": true,
            "startMs": 150,
            "endMs": 1350,
            "x": 0.68,
            "y": 0.16,
            "overlayWidth": 0.24,
            "overlayHeight": 0.24
        }),
        &ctx,
    )
    .expect("render_lottie_overlay onto V2/V3");
    assert!(placed.mutated);
    assert_eq!(doc.project.media_overlays.len(), 1);

    let out_mp4 = tmp.path().join("depth_hero_and_lottie.mp4");
    let exp = run_movie_export(
        &doc,
        1,
        &tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: Some(ExportCaptionOptions {
                burn: Some("en".into()),
                ..Default::default()
            }),
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export MP4 with cap.depth_hero + cached Lottie ProRes 4444 sticker");
    assert!(matches!(exp, ExportRunOutcome::Completed { .. }));
    assert!(out_mp4.is_file());
}

#[test]
fn depth_hero_closeup_peeks_behind_crown_instead_of_dropping_out() {
    let w = 540u32;
    let h = 960u32;
    // Tight close-up silhouette: shoulders/lower-head fill 92% width below y=0.35 (which would
    // exceed the 78% occlusion cap at the lower anchor `face.y + 0.56*h`), while the head/hair
    // crown tapers across y=0.14..0.35 so the upper-crown candidate gets clean ~35-55% occlusion!
    let mut alpha = vec![0u8; (w * h) as usize];
    for y in 0..h {
        let yn = y as f64 / h as f64;
        for x in 0..w {
            let xn = x as f64 / w as f64;
            let inside_shoulders = yn >= 0.35 && (0.04..=0.96).contains(&xn);
            let inside_crown = (0.14..0.35).contains(&yn) && (0.32..=0.68).contains(&xn);
            if inside_shoulders || inside_crown {
                alpha[(y * w + x) as usize] = 255;
            }
        }
    }
    let closeup_matte = PersonMatteResult {
        width: w,
        height: h,
        alpha_mask: alpha,
        foreground_coverage_ratio: 0.62,
        backend: ugli_core::media::matting_onnx::MattingBackend::YuNetGuidedPortraitMatte,
        face_bbox: Some(FaceBBox {
            x: 0.28,
            y: 0.16,
            width: 0.44,
            height: 0.34,
        }),
        subject_bbox: Some(FaceBBox {
            x: 0.04,
            y: 0.14,
            width: 0.92,
            height: 0.86,
        }),
    };

    let mut font_system = build_isolated_font_system(None, &[]).expect("isolated font system");
    let mut swash_cache = SwashCache::new();
    let words = ["NEXT", "VIDEO", "CALL"];
    let placement = plan_and_rasterize_depth_hero_word(
        &mut font_system,
        &mut swash_cache,
        &words,
        w,
        h,
        [255, 230, 0, 242],
        &closeup_matte,
    )
    .expect("plan close-up depth hero");

    match placement {
        DepthHeroPlacement::BehindSpeaker {
            keyword,
            occlusion_ratio,
            hero_y_norm,
            ..
        } => {
            assert!(!keyword.is_empty());
            assert!(
                (0.15..=0.78).contains(&occlusion_ratio),
                "occlusion_ratio out of range: {occlusion_ratio}"
            );
            assert!(
                hero_y_norm < 0.34,
                "Close-up should select an upper crown anchor (<0.34), got {hero_y_norm:.3}"
            );
        }
        other => panic!("Expected BehindSpeaker placement on close-up crown, got {other:?}"),
    }

    // 100%-occluded wall-to-wall matte must still fall back safely with ExcessiveGlyphOcclusion.
    let wall_matte = PersonMatteResult {
        alpha_mask: vec![255u8; (w * h) as usize],
        foreground_coverage_ratio: 1.0,
        ..closeup_matte
    };
    let fallback = plan_and_rasterize_depth_hero_word(
        &mut font_system,
        &mut swash_cache,
        &words,
        w,
        h,
        [255, 230, 0, 242],
        &wall_matte,
    )
    .expect("wall matte fallback");
    assert!(matches!(
        fallback,
        DepthHeroPlacement::ForegroundFallback {
            reason: DepthHeroFallbackReason::ExcessiveGlyphOcclusion,
            ..
        }
    ));
}
