//! ONNX `cap.depth_hero` Depth Captions (`85%`-width condensed `Anton` hero keyword behind speaker
//! with `>= 15%` occlusion fallback check) & `blake3`-cached transparent `.webm`/`.mov` Lottie Sticker Adapter (`CRE-13`).

use crate::{
    catalog::validators::validate_dotlottie_archive_bytes,
    media::matting_onnx::PersonMatteResult,
    render::lottie_svg::{
        RasterizedVectorFrame, inspect_lottie_capability, render_lottie_frame_rgba,
    },
    typography::{TextRasterRequest, rasterize_text_rgba},
};
use cosmic_text::{Align, FontSystem, SwashCache};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};
use uuid::Uuid;

/// Target horizontal span (`85%` of canvas width) for `cap.depth_hero` condensed `Anton` hero words (`motionsmith` spec).
pub const HERO_WORD_WIDTH_RATIO: f32 = 0.85;
/// Minimum speaker-over-glyph occlusion ratio (`15%`) required for authentic depth layering (`CRE-13`).
pub const MIN_SPEAKER_HERO_OCCLUSION: f64 = 0.15;
/// Maximum speaker-over-glyph occlusion ratio (`78%`) before falling back to foreground for legibility.
pub const MAX_SPEAKER_HERO_OCCLUSION: f64 = 0.78;

const STICKER_ARROW_PULSE_JSON: &str = include_str!(
    "../../../resources/hyperframes-templates/lottie-player/stickers/arrow_pulse.json"
);
const STICKER_SPARKLE_BURST_JSON: &str = include_str!(
    "../../../resources/hyperframes-templates/lottie-player/stickers/sparkle_burst.json"
);
const STICKER_CHECK_BADGE_JSON: &str = include_str!(
    "../../../resources/hyperframes-templates/lottie-player/stickers/check_badge.json"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepthHeroFallbackReason {
    InsufficientSpeakerCover,
    ExcessiveGlyphOcclusion,
    NoHeroKeyword,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DepthHeroPlacement {
    BehindSpeaker {
        keyword: String,
        occlusion_ratio: f64,
        hero_y_norm: f64,
        full_canvas_rgba: RasterizedVectorFrame,
    },
    ForegroundFallback {
        keyword: Option<String>,
        occlusion_ratio: f64,
        reason: DepthHeroFallbackReason,
    },
}

const HERO_STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "your", "have", "just", "into", "when",
    "what", "were", "will", "they", "them", "then", "than", "very", "also", "here", "there",
    "about", "would", "could", "should", "their", "these", "those", "been", "being", "some",
];

/// Picks the highest-impact hero word from a phrase/cue (`300%`, `$10K`, `10X`, or longest salient content word).
pub fn select_depth_hero_keyword(words: &[&str]) -> Option<String> {
    let mut best: Option<(i32, String)> = None;
    for raw in words {
        let trimmed =
            raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '%' && c != '$' && c != '+');
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let char_count = trimmed.chars().count();
        if HERO_STOPWORDS.contains(&lower.as_str()) && words.len() > 1 {
            continue;
        }
        let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
        let has_metric_sym =
            trimmed.contains('%') || trimmed.contains('$') || trimmed.contains('+');
        let mut score = (char_count.min(14) as i32) * 10;
        if has_digit {
            score += 90;
        }
        if has_metric_sym {
            score += 45;
        }
        if char_count < 2 && !has_digit {
            score -= 30;
        }
        let upper = trimmed.to_uppercase();
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, upper));
        }
    }
    best.map(|(_, w)| w)
}

/// Shapes and scales `keyword` in condensed `Anton` (`SIL OFL-1.1`) to `85%` of `canvas_width`,
/// positions it behind the speaker's head/upper-shoulders, and checks the `>= 15%` speaker occlusion
/// window against `matte` (`CRE-13`).
pub fn plan_and_rasterize_depth_hero_word(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    cue_words: &[&str],
    canvas_width: u32,
    canvas_height: u32,
    color_rgba: [u8; 4],
    matte: &PersonMatteResult,
) -> Result<DepthHeroPlacement, String> {
    let Some(keyword) = select_depth_hero_keyword(cue_words) else {
        return Ok(DepthHeroPlacement::ForegroundFallback {
            keyword: None,
            occlusion_ratio: 0.0,
            reason: DepthHeroFallbackReason::NoHeroKeyword,
        });
    };

    let target_w = (canvas_width as f32 * HERO_WORD_WIDTH_RATIO).max(64.0);
    // Shape once at reference `200px` in `font.anton` to measure intrinsic aspect ratio, then render at exact `85%`-width font size!
    let probe = rasterize_text_rgba(
        font_system,
        swash_cache,
        &TextRasterRequest {
            text: &keyword,
            font_id_or_family: "font.anton",
            font_size_px: 200.0,
            line_height_mult: 1.05,
            weight: 400,
            italic: false,
            color_rgba,
            max_width_px: None,
            padding_px: 4,
            align: Some(Align::Center),
        },
    )?;
    let probe_glyph_w = probe.metrics.width_px.max(12.0);
    let fitted_font_px = (200.0 * (target_w / probe_glyph_w)).clamp(28.0, 560.0);

    let mut rendered = rasterize_text_rgba(
        font_system,
        swash_cache,
        &TextRasterRequest {
            text: &keyword,
            font_id_or_family: "font.anton",
            font_size_px: fitted_font_px,
            line_height_mult: 1.05,
            weight: 400,
            italic: false,
            color_rgba,
            max_width_px: None,
            padding_px: 6,
            align: Some(Align::Center),
        },
    )?;

    // Scale buffer bilinearly if `fitted_font_px` hit the `560px` cap or slightly overshot `85%` canvas width
    let desired_buf_w = (target_w.round() as u32).clamp(32, canvas_width.saturating_sub(8).max(32));
    if (rendered.width as i32 - desired_buf_w as i32).unsigned_abs() > (canvas_width / 25).max(6)
        && rendered.width > 4
        && rendered.height > 4
    {
        let scale_ratio = desired_buf_w as f32 / rendered.width as f32;
        let desired_buf_h =
            ((rendered.height as f32 * scale_ratio).round() as u32).clamp(16, canvas_height / 2);
        rendered.straight_rgba = resize_straight_rgba_bilinear(
            &rendered.straight_rgba,
            rendered.width,
            rendered.height,
            desired_buf_w,
            desired_buf_h,
        );
        rendered.width = desired_buf_w;
        rendered.height = desired_buf_h;
    }

    // Evaluate candidate vertical anchors so both medium shots (behind shoulders/neck) and
    // tight close-ups (peeking behind the crown/top of hair) find a clean 15%..78% depth overlap
    // instead of silently dropping out when a speaker's shoulders fill the lower frame.
    let mut candidate_ys: Vec<f64> = if let Some(face) = matte.face_bbox {
        vec![
            (face.y + 0.56 * face.height).clamp(0.14, 0.48),
            (face.y + 0.24 * face.height).clamp(0.14, 0.48),
            (face.y + 0.04 * face.height).clamp(0.12, 0.46),
            (face.y - 0.14 * face.height).clamp(0.12, 0.46),
            (face.y - 0.28 * face.height).clamp(0.12, 0.44),
        ]
    } else if let Some(subj) = matte.subject_bbox {
        vec![
            (subj.y + 0.26 * subj.height).clamp(0.14, 0.48),
            (subj.y + 0.12 * subj.height).clamp(0.12, 0.46),
        ]
    } else {
        vec![0.30, 0.20]
    };
    candidate_ys.dedup_by(|a, b| (*a - *b).abs() < 0.02);

    let dst_x = (canvas_width as i32 - rendered.width as i32) / 2;
    let measure_occlusion = |y_norm: f64| -> (i32, f64) {
        let dst_y =
            ((y_norm * f64::from(canvas_height)).round() as i32) - (rendered.height as i32 / 2);
        let mut glyph_pixels = 0usize;
        let mut occluded_pixels = 0usize;
        for sy in 0..(rendered.height as i32) {
            let cy = dst_y + sy;
            if cy < 0 || cy >= canvas_height as i32 {
                continue;
            }
            for sx in 0..(rendered.width as i32) {
                let cx = dst_x + sx;
                if cx < 0 || cx >= canvas_width as i32 {
                    continue;
                }
                let src_i = ((sy as usize) * (rendered.width as usize) + (sx as usize)) * 4;
                if rendered.straight_rgba[src_i + 3] >= 64 {
                    glyph_pixels += 1;
                    let dst_px = (cy as usize) * (canvas_width as usize) + (cx as usize);
                    if matte.alpha_mask.get(dst_px).copied().unwrap_or(0) >= 128 {
                        occluded_pixels += 1;
                    }
                }
            }
        }
        let ratio = if glyph_pixels == 0 {
            0.0
        } else {
            occluded_pixels as f64 / glyph_pixels as f64
        };
        (dst_y, ratio)
    };

    const IDEAL_OCCLUSION: f64 = 0.40;
    let mut best_valid: Option<(f64, i32, f64)> = None;
    let mut best_fallback: Option<(f64, f64)> = None;
    for y_norm in candidate_ys {
        let (dst_y, ratio) = measure_occlusion(y_norm);
        if (MIN_SPEAKER_HERO_OCCLUSION..=MAX_SPEAKER_HERO_OCCLUSION).contains(&ratio) {
            let dist = (ratio - IDEAL_OCCLUSION).abs();
            if best_valid
                .map(|(_, _, prev_r)| dist < (prev_r - IDEAL_OCCLUSION).abs())
                .unwrap_or(true)
            {
                best_valid = Some((y_norm, dst_y, ratio));
            }
        } else {
            let dist = if ratio < MIN_SPEAKER_HERO_OCCLUSION {
                MIN_SPEAKER_HERO_OCCLUSION - ratio
            } else {
                ratio - MAX_SPEAKER_HERO_OCCLUSION
            };
            if best_fallback
                .map(|(_, prev_dist)| dist < prev_dist)
                .unwrap_or(true)
            {
                best_fallback = Some((ratio, dist));
            }
        }
    }

    let Some((hero_y_norm, dst_y, occlusion_ratio)) = best_valid else {
        let fallback_ratio = best_fallback.map(|(r, _)| r).unwrap_or(0.0);
        let reason = if fallback_ratio < MIN_SPEAKER_HERO_OCCLUSION {
            DepthHeroFallbackReason::InsufficientSpeakerCover
        } else {
            DepthHeroFallbackReason::ExcessiveGlyphOcclusion
        };
        return Ok(DepthHeroPlacement::ForegroundFallback {
            keyword: Some(keyword),
            occlusion_ratio: fallback_ratio,
            reason,
        });
    };

    let mut full_rgba = vec![0u8; (canvas_width as usize) * (canvas_height as usize) * 4];
    for sy in 0..(rendered.height as i32) {
        let cy = dst_y + sy;
        if cy < 0 || cy >= canvas_height as i32 {
            continue;
        }
        for sx in 0..(rendered.width as i32) {
            let cx = dst_x + sx;
            if cx < 0 || cx >= canvas_width as i32 {
                continue;
            }
            let src_i = ((sy as usize) * (rendered.width as usize) + (sx as usize)) * 4;
            if rendered.straight_rgba[src_i + 3] == 0 {
                continue;
            }
            let dst_px = (cy as usize) * (canvas_width as usize) + (cx as usize);
            let dst_i = dst_px * 4;
            full_rgba[dst_i..dst_i + 4].copy_from_slice(&rendered.straight_rgba[src_i..src_i + 4]);
        }
    }

    Ok(DepthHeroPlacement::BehindSpeaker {
        keyword,
        occlusion_ratio,
        hero_y_norm,
        full_canvas_rgba: RasterizedVectorFrame {
            width: canvas_width,
            height: canvas_height,
            straight_rgba: full_rgba,
        },
    })
}

fn resize_straight_rgba_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut dst = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        for dx in 0..dw {
            let fx =
                ((dx as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f32;
            let out_i = (dy * dw + dx) * 4;
            for c in 0..4 {
                let p00 = f32::from(src[(y0 * sw + x0) * 4 + c]);
                let p10 = f32::from(src[(y0 * sw + x1) * 4 + c]);
                let p01 = f32::from(src[(y1 * sw + x0) * 4 + c]);
                let p11 = f32::from(src[(y1 * sw + x1) * 4 + c]);
                let top = p00 + (p10 - p00) * wx;
                let bot = p01 + (p11 - p01) * wx;
                dst[out_i + c] = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

// ============================================================================
// Curated CC0-1.0 Lottie Stickers & `blake3`-Cached Alpha Clip Adapter (`CRE-13`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinLottieSticker {
    pub id: String,
    pub name: String,
    pub category: String,
    pub duration_ms: u32,
    pub width: u32,
    pub height: u32,
    pub license: String,
    pub tags_csv: String,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LottieAlphaContainer {
    WebmVp9,
    MovProRes4444,
}

impl LottieAlphaContainer {
    pub fn ext(self) -> &'static str {
        match self {
            Self::WebmVp9 => "webm",
            Self::MovProRes4444 => "mov",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "webm" | "vp9" | "webm_vp9" => Some(Self::WebmVp9),
            "mov" | "prores" | "prores4444" | "mov_prores4444" => Some(Self::MovProRes4444),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedLottieAlphaClip {
    pub cache_key: String,
    pub clip_path: PathBuf,
    pub container: LottieAlphaContainer,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u32,
    pub frame_count: u32,
    pub was_cache_hit: bool,
    pub render_ms: u64,
}

/// Returns the 3 curated first-party `CC0-1.0` animated Lottie stickers (`CRE-13`).
pub fn builtin_cc0_lottie_stickers() -> Vec<BuiltinLottieSticker> {
    vec![
        BuiltinLottieSticker {
            id: "sticker.arrow_pulse".into(),
            name: "Arrow Pulse Pointer".into(),
            category: "Callouts".into(),
            duration_ms: 1500,
            width: 512,
            height: 512,
            license: "CC0-1.0".into(),
            tags_csv: "arrow,pointer,callout,pulse,cta,highlight".into(),
            description: "Ugli Pulp #FF5500 directional callout arrow with spring entrance and subtle bounce.".into(),
        },
        BuiltinLottieSticker {
            id: "sticker.sparkle_burst".into(),
            name: "Sparkle Burst Accent".into(),
            category: "Accents".into(),
            duration_ms: 1400,
            width: 512,
            height: 512,
            license: "CC0-1.0".into(),
            tags_csv: "sparkle,star,burst,magic,accent,hook".into(),
            description: "Warm Pith & Pulp 4-point star sparkle burst for emphasis beats.".into(),
        },
        BuiltinLottieSticker {
            id: "sticker.check_badge".into(),
            name: "Verified Check Badge".into(),
            category: "Badges".into(),
            duration_ms: 1600,
            width: 512,
            height: 512,
            license: "CC0-1.0".into(),
            tags_csv: "check,verified,badge,done,success,green".into(),
            description: "Rind #22C55E circular success badge with spring checkmark pop.".into(),
        },
    ]
}

pub fn builtin_lottie_sticker_json(sticker_id: &str) -> Option<&'static str> {
    match sticker_id.trim() {
        "sticker.arrow_pulse" | "arrow_pulse" | "lottie.arrow_point" => {
            Some(STICKER_ARROW_PULSE_JSON)
        }
        "sticker.sparkle_burst" | "sparkle_burst" | "lottie.pulse_ring" => {
            Some(STICKER_SPARKLE_BURST_JSON)
        }
        "sticker.check_badge" | "check_badge" | "lottie.check_success" => {
            Some(STICKER_CHECK_BADGE_JSON)
        }
        _ => None,
    }
}

/// Resolves a Lottie `.json` payload from either a built-in `CC0-1.0` `sticker_id`, a local `.json`
/// Lottie file, or a PKZIP `.lottie` archive (enforcing `CRE-12` 50 MiB zip-bomb & expression checks).
pub fn load_validated_lottie_json_from_path_or_id(
    sticker_id: Option<&str>,
    file_path: Option<&Path>,
) -> Result<String, String> {
    if let Some(id) = sticker_id.map(str::trim).filter(|s| !s.is_empty()) {
        let json_str = builtin_lottie_sticker_json(id)
            .ok_or_else(|| format!("Unknown built-in Lottie sticker `{id}`."))?;
        let _ = inspect_lottie_capability(json_str)?;
        return Ok(json_str.to_owned());
    }
    let path = file_path.ok_or_else(|| "Provide either `stickerId` or `lottiePath`.".to_owned())?;
    let bytes =
        fs::read(path).map_err(|e| format!("Failed reading Lottie `{}`: {e}", path.display()))?;
    if bytes.starts_with(b"PK\x03\x04") {
        let (_meta, entries) =
            validate_dotlottie_archive_bytes(&bytes).map_err(|e| e.to_string())?;
        let anim_entry = entries
            .into_iter()
            .find(|e| {
                e.relative_path.starts_with("animations/") && e.relative_path.ends_with(".json")
            })
            .ok_or_else(|| "No animations/*.json entry found in .lottie archive.".to_owned())?;
        let anim_json = String::from_utf8(anim_entry.bytes)
            .map_err(|e| format!("Invalid UTF-8 in .lottie animation entry: {e}"))?;
        let _ = inspect_lottie_capability(&anim_json)?;
        return Ok(anim_json);
    }
    let json_str = String::from_utf8(bytes)
        .map_err(|e| format!("Lottie JSON `{}` is not valid UTF-8: {e}", path.display()))?;
    let _ = inspect_lottie_capability(&json_str)?;
    Ok(json_str)
}

fn ffmpeg_supports_libvpx_vp9(ffmpeg_bin: &Path) -> bool {
    Command::new(ffmpeg_bin)
        .args(["-nostdin", "-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("libvpx-vp9"))
}

/// Renders and caches a validated Lottie composition into a straight-alpha `.webm` (`libvpx-vp9` `yuva420p`)
/// or `.mov` (`prores_ks` ProRes 4444 `yuva444p10le`) video clip under `<cache_root>/lottie_alpha/` (`CRE-13`).
///
/// Automatically falls back from `WebmVp9` to `MovProRes4444` if the provided `ffmpeg_bin` was built
/// without `--enable-libvpx` (e.g. legacy Studio FFmpeg).
pub fn ensure_cached_lottie_alpha_clip(
    lottie_json: &str,
    requested_container: LottieAlphaContainer,
    target_width: Option<u32>,
    target_height: Option<u32>,
    target_fps: Option<u32>,
    cache_root: &Path,
    ffmpeg_bin: &Path,
) -> Result<CachedLottieAlphaClip, String> {
    let started = Instant::now();
    let container = if requested_container == LottieAlphaContainer::WebmVp9
        && !ffmpeg_supports_libvpx_vp9(ffmpeg_bin)
    {
        LottieAlphaContainer::MovProRes4444
    } else {
        requested_container
    };
    let _ = inspect_lottie_capability(lottie_json)?;
    let root: Value =
        serde_json::from_str(lottie_json).map_err(|e| format!("Invalid Lottie JSON: {e}"))?;

    let comp_w = (root["w"].as_f64().unwrap_or(512.0).round() as u32).clamp(16, 2048);
    let comp_h = (root["h"].as_f64().unwrap_or(512.0).round() as u32).clamp(16, 2048);
    let comp_fps = (root["fr"].as_f64().unwrap_or(30.0).round() as u32).clamp(10, 60);
    let ip = root["ip"].as_f64().unwrap_or(0.0);
    let op = root["op"].as_f64().unwrap_or(45.0);
    let dur_sec = ((op - ip) / root["fr"].as_f64().unwrap_or(30.0).max(1.0)).clamp(0.1, 30.0);

    let out_w = ((target_width.unwrap_or(comp_w).clamp(16, 2048)) / 2) * 2;
    let out_h = ((target_height.unwrap_or(comp_h).clamp(16, 2048)) / 2) * 2;
    let fps = target_fps.unwrap_or(comp_fps).clamp(10, 60);
    let frame_count = ((dur_sec * f64::from(fps)).round() as u32).clamp(2, 1800);
    let duration_ms = ((f64::from(frame_count) / f64::from(fps)) * 1000.0).round() as u32;

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ugli_lottie_alpha_v1:");
    hasher.update(container.ext().as_bytes());
    hasher.update(format!(":{out_w}x{out_h}@{fps}:").as_bytes());
    hasher.update(lottie_json.as_bytes());
    let cache_key = hasher.finalize().to_hex().to_string();

    let cache_dir = cache_root.join("lottie_alpha");
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("Failed creating lottie_alpha cache dir: {e}"))?;
    let final_path = cache_dir.join(format!("{cache_key}.{}", container.ext()));
    if final_path.is_file() {
        return Ok(CachedLottieAlphaClip {
            cache_key,
            clip_path: final_path,
            container,
            width: out_w,
            height: out_h,
            fps,
            duration_ms,
            frame_count,
            was_cache_hit: true,
            render_ms: started.elapsed().as_millis() as u64,
        });
    }

    let tmp_path = cache_dir.join(format!(
        ".{cache_key}.{}.{}",
        Uuid::now_v7(),
        container.ext()
    ));
    let size_arg = format!("{out_w}x{out_h}");
    let fps_arg = fps.to_string();

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &size_arg,
        "-r",
        &fps_arg,
        "-i",
        "pipe:0",
    ]);
    match container {
        LottieAlphaContainer::WebmVp9 => {
            cmd.args([
                "-c:v",
                "libvpx-vp9",
                "-pix_fmt",
                "yuva420p",
                "-auto-alt-ref",
                "0",
                "-b:v",
                "1M",
                "-an",
            ]);
        }
        LottieAlphaContainer::MovProRes4444 => {
            cmd.args([
                "-c:v",
                "prores_ks",
                "-profile:v",
                "4444",
                "-pix_fmt",
                "yuva444p10le",
                "-an",
            ]);
        }
    }
    cmd.arg(&tmp_path);

    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed spawning ffmpeg for Lottie alpha encode: {e}"))?;

    let mut pipe_write_err: Option<String> = None;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Missing ffmpeg stdin for Lottie encode".to_owned())?;
        for f_idx in 0..frame_count {
            let t_sec = f64::from(f_idx) / f64::from(fps);
            let frame = render_lottie_frame_rgba(lottie_json, t_sec, Some(out_w), Some(out_h))?;
            if let Err(e) = stdin.write_all(&frame.straight_rgba) {
                pipe_write_err = Some(e.to_string());
                break;
            }
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for ffmpeg Lottie encode: {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(&tmp_path);
        let stderr_msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "ffmpeg Lottie alpha encode failed: {}",
            if stderr_msg.is_empty() {
                pipe_write_err.unwrap_or_else(|| "unknown ffmpeg error".into())
            } else {
                stderr_msg
            }
        ));
    }
    if let Some(e) = pipe_write_err {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed streaming Lottie RGBA frame to ffmpeg: {e}"));
    }
    fs::rename(&tmp_path, &final_path)
        .map_err(|e| format!("Failed committing cached Lottie alpha clip: {e}"))?;

    Ok(CachedLottieAlphaClip {
        cache_key,
        clip_path: final_path,
        container,
        width: out_w,
        height: out_h,
        fps,
        duration_ms,
        frame_count,
        was_cache_hit: false,
        render_ms: started.elapsed().as_millis() as u64,
    })
}
